//! Opt-in, text-free worker diagnostics. Never enqueue a key, candidate,
//! application, focus identity, or the planner's detailed explanation.
use crate::types::{Abstain, AutomaticCheck, Language};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::Instant;

type Sender = mpsc::SyncSender<(u64, Event)>;
static OUTPUT: OnceLock<Option<Sender>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

enum Event {
    Search {
        elapsed_us: u128,
        layout: Option<Language>,
        context: bool,
        language: Option<Language>,
        rule: Option<&'static str>,
        abstain: Option<Abstain>,
    },
    Validated {
        elapsed_us: u128,
        write: bool,
    },
    Delivery {
        elapsed_us: u128,
        result: AutomaticCheck,
    },
    Committed {
        undo: bool,
    },
    Cancelled(&'static str),
}

impl Event {
    fn write(&self, id: u64, output: &mut impl Write) -> std::io::Result<()> {
        match *self {
            Self::Search { elapsed_us, layout, context, language, rule, abstain } => writeln!(output,
                "recast search id={id} elapsed_us={elapsed_us} layout={layout:?} language={language:?} context={context} rule={} gate={} lead={:?}",
                rule.unwrap_or("-"), abstain.map_or("-", |a| a.tag), abstain.and_then(|a| a.lead)),
            Self::Validated { elapsed_us, write } => writeln!(output,
                "recast validated id={id} elapsed_us={elapsed_us} write={write}"),
            Self::Delivery { elapsed_us, result } => writeln!(output,
                "recast delivery id={id} elapsed_us={elapsed_us} result={result:?}"),
            Self::Committed { undo } => writeln!(output, "recast committed id={id} undo={undo}"),
            Self::Cancelled(reason) => writeln!(output, "recast cancelled id={id} reason={reason}"),
        }
    }
}

// A stalled pipe cannot block capture or an edit. The diagnostic thread
// sleeps until a worker offers an event. A full queue drops diagnostics.
fn output() -> Option<&'static Sender> {
    OUTPUT
        .get_or_init(|| {
            if !crate::settings::flag("RECAST_DEBUG", false) {
                return None;
            }
            let (sender, receiver) = mpsc::sync_channel::<(u64, Event)>(64);
            std::thread::Builder::new()
                .name("recast-trace".into())
                .spawn(move || {
                    for (id, event) in receiver {
                        if event.write(id, &mut std::io::stdout()).is_err() {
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
    sender: Sender,
    id: u64,
    started: Instant,
    cancellation: Option<&'static str>,
}

impl Trace {
    pub(super) fn start() -> Option<Self> {
        Some(Self::new(output()?.clone()))
    }

    fn new(sender: Sender) -> Self {
        Self {
            sender,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            started: Instant::now(),
            cancellation: Some("stale_search"),
        }
    }

    fn send(&self, event: Event) {
        let _ = self.sender.try_send((self.id, event));
    }

    pub(super) fn search(
        &self,
        layout: Option<Language>,
        context: bool,
        outcome: &crate::dictionary::Outcome,
    ) {
        self.send(Event::Search {
            elapsed_us: self.started.elapsed().as_micros(),
            layout,
            context,
            language: outcome.lang,
            rule: outcome.rule,
            abstain: outcome.abstain,
        });
    }

    pub(super) fn cancel(mut self, reason: &'static str) {
        self.cancellation = Some(reason);
    }

    pub(super) fn validated(&mut self, write: bool) {
        self.send(Event::Validated {
            elapsed_us: self.started.elapsed().as_micros(),
            write,
        });
        self.cancellation = write.then_some("before_delivery");
        self.started = Instant::now();
    }

    pub(super) fn delivery(&mut self, result: AutomaticCheck) {
        // Acknowledgement alone cannot grant undo ownership. Capture may
        // still have changed while the native write was in flight.
        self.cancellation = match result {
            AutomaticCheck::Verified => Some("after_delivery"),
            #[cfg(any(test, not(target_os = "macos")))]
            AutomaticCheck::Queued => Some("after_delivery"),
            _ => None,
        };
        self.send(Event::Delivery {
            elapsed_us: self.started.elapsed().as_micros(),
            result,
        });
    }

    pub(super) fn committed(&mut self, undo: bool) {
        self.cancellation = None;
        self.send(Event::Committed { undo });
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        if let Some(reason) = self.cancellation {
            self.send(Event::Cancelled(reason));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_does_not_copy_planner_text() {
        let (tx, rx) = mpsc::sync_channel(1);
        let trace = Trace::new(tx);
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
        let (id, event) = rx.try_recv().unwrap();
        event.write(id, &mut bytes).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("english_keep_original") && text.contains("1.25"));
        assert!(!text.contains("sentinelquartz"));
        drop(trace);
        assert!(
            matches!(rx.try_recv(), Ok((same, Event::Cancelled("stale_search"))) if same == id)
        );
    }

    #[test]
    fn overlapping_attempts_keep_their_ids_through_ownership_checks() {
        let (tx, rx) = mpsc::sync_channel(10);
        let mut first = Trace::new(tx.clone());
        let mut second = Trace::new(tx);
        assert_ne!(first.id, second.id);
        let ids = [first.id, second.id];
        first.validated(true);
        second.validated(true);
        second.delivery(AutomaticCheck::Verified);
        first.delivery(AutomaticCheck::Verified);
        first.committed(true);
        drop(second);
        drop(first);
        let rows: Vec<_> = rx.into_iter().collect();
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            [ids[0], ids[1], ids[1], ids[0], ids[0], ids[1]]
        );
        assert!(matches!(rows[4].1, Event::Committed { undo: true }));
        assert!(matches!(rows[5].1, Event::Cancelled("after_delivery")));
    }
}
