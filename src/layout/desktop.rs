//! Optional AT-SPI adapter, isolated from the keyboard process and bounded by deadlines.
use super::reply::wait_ready;
use nix::poll::PollFlags;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Helper {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    sequence: u64,
}
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Helper {
    fn start() -> Option<Self> {
        Self::start_with(include_str!("../../scripts/linux_desktop.py"))
    }

    fn start_with(script: &str) -> Option<Self> {
        let mut child = Command::new("python3")
            .args(["-I", "-u", "-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let input = child.stdin.take()?;
        let output = child.stdout.take()?;
        let mut helper = Self {
            child,
            input,
            output,
            sequence: 0,
        };
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        fcntl(
            helper.input.as_raw_fd(),
            FcntlArg::F_SETFL(OFlag::O_NONBLOCK),
        )
        .ok()?;
        fcntl(
            helper.output.as_raw_fd(),
            FcntlArg::F_SETFL(OFlag::O_NONBLOCK),
        )
        .ok()?;
        helper
            .read(Instant::now() + Duration::from_secs(2))?
            .get("ready")?
            .as_bool()?
            .then_some(helper)
    }
    fn read(&mut self, deadline: Instant) -> Option<Value> {
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        while Instant::now() < deadline {
            match self.output.read(&mut buffer) {
                Ok(0) => return None,
                Ok(count) => {
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.len() > 512 * 1024 {
                        return None;
                    }
                    if bytes.last() == Some(&b'\n') {
                        return serde_json::from_slice(&bytes).ok();
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    wait_ready(&self.output, PollFlags::POLLIN, deadline)?
                }
                Err(_) => return None,
            }
        }
        None
    }
    fn request(&mut self, mut request: Value, timeout: Duration) -> Option<Value> {
        self.sequence = self.sequence.wrapping_add(1);
        request["sequence"] = json!(self.sequence);
        request["deadline"] = json!(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs_f64()
                + timeout.as_secs_f64()
        );
        let mut bytes = serde_json::to_vec(&request).ok()?;
        if bytes.len() > 512 * 1024 {
            return None;
        }
        bytes.push(b'\n');
        let deadline = Instant::now() + timeout;
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() && Instant::now() < deadline {
            match self.input.write(remaining) {
                Ok(0) => return None,
                Ok(count) => remaining = &remaining[count..],
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    wait_ready(&self.input, PollFlags::POLLOUT, deadline)?
                }
                Err(_) => return None,
            }
        }
        if !remaining.is_empty() {
            return None;
        }
        let response = self.read(deadline)?;
        (response.get("sequence")?.as_u64()? == self.sequence).then(|| response["answer"].clone())
    }
}
static HELPER: Mutex<(Option<Helper>, Option<Instant>)> = Mutex::new((None, None));

/// Display-only messages must never start a helper or wait for its reply.
/// On Linux a nonblocking pipe write up to PIPE_BUF is all-or-nothing,
/// so dropping a busy notification cannot corrupt the next edit request.
pub fn notify(mut request: Value) {
    let Ok(mut state) = HELPER.try_lock() else {
        return;
    };
    let Some(helper) = state.0.as_mut() else {
        return;
    };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return;
    };
    request["notify"] = json!(true);
    request["deadline"] = json!(now.as_secs_f64() + 0.2);
    if let Ok(mut bytes) = serde_json::to_vec(&request) {
        bytes.push(b'\n');
        if bytes.len() <= 4096 {
            let _ = helper.input.write(&bytes);
        }
    }
}

pub fn request(request: Value) -> Option<Value> {
    if !crate::settings::flag("RECAST_DESKTOP_HELPER", true) {
        return None;
    }
    let mut state = HELPER.try_lock().ok()?;
    if state.0.is_none() {
        if state
            .1
            .is_some_and(|last| last.elapsed() < Duration::from_secs(5))
        {
            return None;
        }
        state.1 = Some(Instant::now());
        let _ = std::thread::Builder::new().spawn(|| {
            let helper = Helper::start();
            if let Ok(mut state) = HELPER.lock() {
                state.0 = helper;
            }
        });
        return None;
    }
    let timeout = match request["action"].as_str()? {
        "focus" | "replacement_target" => Duration::from_millis(30),
        "replace" | "replace_suffix" => Duration::from_secs(1),
        _ => Duration::from_millis(250),
    };
    let response = state.0.as_mut()?.request(request, timeout);
    if response.is_none() {
        state.0 = None;
        state.1 = Some(Instant::now());
    }
    response.filter(|value| !value.is_null())
}

pub fn focus() -> Option<super::Focus> {
    let value = request(json!({"action":"focus"}))?;
    Some(super::Focus {
        id: value["id"].as_str()?.into(),
        control: Some(value["id"].as_str()?.into()),
        blocked: value["blocked"].as_bool()?,
        app: Some(value["app"].as_str()?.into()),
    })
}

/// Probe editable-text capability without reading the control's contents.
/// A prepared native edit can bypass waits needed only by keycode replay.
pub enum ReplacementTarget {
    Native(String),
    Blocked,
}

pub fn replacement_target(control: Option<&str>) -> Option<ReplacementTarget> {
    classify_target(
        control,
        request(json!({"action":"replacement_target"})).as_ref(),
    )
}

fn classify_target(control: Option<&str>, reply: Option<&Value>) -> Option<ReplacementTarget> {
    use ReplacementTarget::*;
    // A lost reply must never downgrade a known native field to blind replay.
    let Some(reply) = reply else {
        return control.map(|_| Blocked);
    };
    let Some(id) = reply["id"].as_str() else {
        return Some(Blocked);
    };
    if reply["blocked"] != false || Some(id) != control {
        return Some(Blocked);
    }
    if reply["unsupported"] == true {
        return None;
    }
    Some(Native(id.to_owned()))
}

#[test]
fn native_target_cannot_be_retargeted_or_downgraded() {
    use ReplacementTarget::*;
    let field = json!({"id":"a", "blocked":false});
    let fallback = json!({"id":"a", "blocked":false, "unsupported":true});
    for reply in [
        None,
        Some(&field),
        Some(&fallback),
        Some(&json!({"blocked":true})),
    ] {
        assert!(matches!(classify_target(Some("b"), reply), Some(Blocked)));
    }
    assert!(matches!(classify_target(None, Some(&field)), Some(Blocked)));
    assert!(matches!(classify_target(Some("a"), Some(&field)), Some(Native(id)) if id == "a"));
    assert!(classify_target(Some("a"), Some(&fallback)).is_none());
    assert!(classify_target(None, None).is_none());
}

#[test]
#[ignore = "synthetic helper IPC without AT-SPI or a desktop"]
fn benchmark_helper_roundtrip() {
    let mut helper = Helper::start_with(
        r#"
import json, sys
print('{"ready":true}')
for line in sys.stdin:
    request = json.loads(line)
    print(json.dumps(dict(sequence=request['sequence'], answer='ok')))
"#,
    )
    .unwrap();
    let mut samples = Vec::new();
    for _ in 0..1000 {
        let start = Instant::now();
        assert_eq!(
            helper
                .request(json!({"action":"focus"}), Duration::from_millis(30))
                .unwrap(),
            "ok"
        );
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    eprintln!(
        "helper IPC n=1000 p50 {:?} p95 {:?} p99 {:?} max {:?}",
        samples[499], samples[949], samples[989], samples[999]
    );
}
