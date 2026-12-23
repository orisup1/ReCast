//! Opt-in, text-free worker diagnostics. Never enqueue a key, candidate,
//! application, focus identity, or the planner's detailed explanation.
use crate::types::{Abstain, AutomaticCheck, Language};
use std::io::Write;
use std::sync::{mpsc, OnceLock};
use std::time::Instant;

static OUTPUT: OnceLock<Option<mpsc::SyncSender<Event>>> = OnceLock::new();

enum Event {
    Search {
        elapsed_us: u128,
        layout: Option<Language>,
        context: bool,
        rule: Option<&'static str>,
        abstain: Option<Abstain>,
    },
    Delivery {
        elapsed_us: u128,
        result: AutomaticCheck,
    },
    Committed {
        undo: bool,
    },
    Cancelled,
}

impl Event {
    fn write(&self, output: &mut impl Write) -> std::io::Result<()> {
        match *self {
            Self::Search { elapsed_us, layout, context, rule, abstain } => writeln!(output,
                "recast search elapsed_us={elapsed_us} layout={layout:?} context={context} rule={} gate={} lead={:?}",
                rule.unwrap_or("-"), abstain.map_or("-", |a| a.tag), abstain.and_then(|a| a.lead)),
            Self::Delivery { elapsed_us, result } => writeln!(output,
                "recast delivery elapsed_us={elapsed_us} result={result:?}"),
            Self::Committed { undo } => writeln!(output, "recast committed undo={undo}"),
            Self::Cancelled => writeln!(output, "recast cancelled before commit"),
        }
    }
}

// A stalled pipe cannot block capture or an edit. The diagnostic thread
// sleeps until a worker offers an event. A full queue drops diagnostics.
fn output() -> Option<&'static mpsc::SyncSender<Event>> {
    OUTPUT
        .get_or_init(|| {
            if !crate::settings::flag("RECAST_DEBUG", false) {
                return None;
            }
            let (sender, receiver) = mpsc::sync_channel::<Event>(64);
            std::thread::Builder::new()
                .name("recast-trace".into())
                .spawn(move || {
                    for event in receiver {
                        if event.write(&mut std::io::stdout()).is_err() {
                            break;
                        }
                    }
                })
                .ok()?;
            Some(sender)
        })
        .as_ref()
}

pub(super) struct Trace {
    sender: mpsc::SyncSender<Event>,
    started: Instant,
    finished: bool,
}

impl Trace {
    pub(super) fn start() -> Option<Self> {
        Some(Self {
            sender: output()?.clone(),
            started: Instant::now(),
            finished: false,
        })
    }

    pub(super) fn search(
        &self,
        layout: Option<Language>,
        context: bool,
        outcome: &crate::dictionary::Outcome,
    ) {
        let _ = self.sender.try_send(Event::Search {
            elapsed_us: self.started.elapsed().as_micros(),
            layout,
            context,
            rule: outcome.rule,
            abstain: outcome.abstain,
        });
    }

    pub(super) fn delivery(&mut self, result: AutomaticCheck) {
        self.finished = true;
        let _ = self.sender.try_send(Event::Delivery {
            elapsed_us: self.started.elapsed().as_micros(),
            result,
        });
    }

    pub(super) fn validated(mut self) {
        self.finished = true;
    }

    pub(super) fn committed(&self, undo: bool) {
        let _ = self.sender.try_send(Event::Committed { undo });
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.sender.try_send(Event::Cancelled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_does_not_copy_planner_text() {
        let (tx, rx) = mpsc::sync_channel(1);
        let trace = Trace {
            sender: tx,
            started: Instant::now(),
            finished: false,
        };
        let outcome = crate::dictionary::Outcome {
            details: "sentinelquartz".into(),
            reason: "sentinelquartz",
            lang: None,
            rule: None,
            fix: None,
            abstain: Some(Abstain {
                tag: "english_keep_original",
                lead: Some(1.25),
            }),
        };
        trace.search(Some(Language::English), true, &outcome);
        // This second send must return immediately despite the full queue.
        trace.search(None, false, &outcome);
        let mut bytes = Vec::new();
        rx.try_recv().unwrap().write(&mut bytes).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("english_keep_original") && text.contains("1.25"));
        assert!(!text.contains("sentinelquartz"));
        drop(trace);
        assert!(matches!(rx.try_recv(), Ok(Event::Cancelled)));
    }
}
