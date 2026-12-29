//! Reading and setting the keyboard layout on Linux, on whatever is running
//! the session.
//!
//! There is no such thing as "the Linux way" to do this. X11 has one (the XKB
//! group, settable by anyone who can open the display) and Wayland deliberately
//! has none — the compositor owns the keymap, and each one exposes its own
//! private way to ask. So this module holds five [`Backend`]s, probed in order
//! of specificity, with unavailable sessions retried after startup. Every one
//! of them answers the same three questions:
//!
//! * [`Backend::names`] — the layouts configured, in order
//! * [`Backend::current`] — which of them is live
//! * [`Backend::set_index`] — make the *n*th one live
//!
//! Everything above that is shared, which is what removes the assumption this
//! module used to be built on. It supported Hyprland only, and hardcoded
//! *layout 0 is English, layout 1 is Hebrew* — so a user with `us,il,ru` had
//! ReCast switching to Russian, and everyone on GNOME, KDE, sway or plain X11
//! had the headline feature silently do nothing at all. The index is now looked
//! up in the list the session reports.
//!
//! # Cost
//!
//! [`crate::layout::current_layout`] is consulted once per word (behind a
//! 300 ms cache) and [`switch_layout_to`] sits in the retype path, so a
//! subprocess here is not free: shelling out to `hyprctl` was measured at
//! **6.3 ms** against **0.11 ms** for the same question over Hyprland's socket,
//! and a correction that changes layout asks twice. Hyprland, sway and X11
//! therefore talk to the session directly — two socket protocols and a bit of
//! Xlib. GNOME on X11 also uses live XKB; its configured-source diagnostics and
//! KDE's D-Bus backend use subprocesses. The cache bounds those query costs.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{language_of_keymap, set_layout_cache, LayoutSwitch};
use crate::types::Language;

// Fixed physical mappings cannot safely interpret arbitrary XKB variants.
fn compatible_keymap(name: &str) -> Option<Language> {
    match name.trim().to_ascii_lowercase().as_str() {
        "us" | "english (us)" => Some(Language::English),
        "il" | "hebrew" => Some(Language::Hebrew),
        _ => None,
    }
}
fn with_variants(layouts: &str, variants: &str) -> Vec<String> {
    let variants: Vec<_> = variants.split(',').collect();
    layouts
        .split(',')
        .enumerate()
        .map(|(index, layout)| {
            match variants
                .get(index)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
            {
                Some(variant) => format!("{}({variant})", layout.trim()),
                None => layout.trim().to_owned(),
            }
        })
        .collect()
}
#[test]
fn variants_never_borrow_the_base_mapping() {
    assert_eq!(with_variants("us,il", "dvorak,"), ["us(dvorak)", "il"]);
    for name in [
        "us(dvorak)",
        "us+colemak",
        "English (US, intl., with dead keys)",
        "il(biblical)",
        "English (US) custom",
    ] {
        assert_eq!(compatible_keymap(name), None);
    }
    assert_eq!(compatible_keymap("us"), Some(Language::English));
    assert_eq!(compatible_keymap("Hebrew"), Some(Language::Hebrew));
}

// ─────────────────────────────────────────────────────────────────────────────
// The backend, retained once its session is available
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    /// Hyprland's control socket.
    Hyprland,
    /// sway (and i3-compatible compositors) over the i3 IPC socket.
    Sway,
    /// KDE Plasma's `org.kde.KeyboardLayouts` D-Bus interface, via a helper.
    Kde,
    /// GNOME's live XKB group on X11, with source diagnostics on Wayland.
    Gnome,
    /// The XKB group, for any X11 session — including GNOME and KDE on X11,
    /// and every window manager that has no opinion of its own.
    X11,
    /// Nothing here can drive the layout. Corrections that would need a switch
    /// are declined rather than typed out under the wrong keymap.
    None,
}

const BACKEND_RETRY: Duration = Duration::from_secs(1);

struct BackendProbe {
    chosen: Option<Backend>,
    attempted: Option<Instant>,
}

impl BackendProbe {
    fn resolve(&mut self, now: Instant, probe: impl FnOnce() -> Option<Backend>) -> Backend {
        if let Some(chosen) = self.chosen {
            return chosen;
        }
        if self
            .attempted
            .is_some_and(|attempted| now.duration_since(attempted) < BACKEND_RETRY)
        {
            return Backend::None;
        }
        self.attempted = Some(now);
        self.chosen = probe();
        self.chosen.unwrap_or(Backend::None)
    }

    fn explicitly_disabled(&self) -> bool {
        self.chosen == Some(Backend::None)
    }
}

/// Session hints remain authoritative while the compositor creates its socket;
/// an already-running XWayland server cannot manage its Wayland layout state.
/// Unknown Wayland sessions must not fall back to XWayland's unrelated XKB state.
fn auto_backend(
    desktop: &str,
    session: Option<&str>,
    hyprland: bool,
    sway: bool,
    kde: bool,
    x11: impl FnOnce() -> bool,
) -> Option<Backend> {
    let desktop = desktop.to_uppercase();
    if hyprland || desktop.contains("HYPRLAND") {
        Some(Backend::Hyprland)
    } else if sway || desktop.contains("SWAY") {
        Some(Backend::Sway)
    } else if kde || desktop.contains("KDE") {
        Some(Backend::Kde)
    } else if desktop.contains("GNOME") || desktop.contains("UNITY") {
        Some(Backend::Gnome)
    } else if session != Some("wayland") && x11() {
        Some(Backend::X11)
    } else {
        None
    }
}

/// Which backend this session gets. Retry an unavailable session rather than
/// making a compositor startup race disable layout correction until restart.
///
/// Order is specificity, not preference: a compositor that owns the keymap has
/// to be asked in its own language, and X11 is the catch-all underneath because
/// XKB works under any X server whatever is drawing the windows. GNOME and KDE
/// retain their own backend identities even on X11. GNOME uses the live XKB
/// group there, while KDE exposes its layout policy over D-Bus.
fn backend() -> Backend {
    backend_state().0
}

/// The second value distinguishes an explicit off setting from an unavailable
/// session, whose watcher and discovery must remain eligible to recover.
fn backend_state() -> (Backend, bool) {
    static BACKEND: Mutex<BackendProbe> = Mutex::new(BackendProbe {
        chosen: None,
        attempted: None,
    });
    let Ok(mut state) = BACKEND.lock() else {
        return (Backend::None, false);
    };
    let chosen = state.resolve(Instant::now(), || {
        // An escape hatch for a session the probe reads wrongly — a compositor
        // that sets XDG_CURRENT_DESKTOP to something unexpected, or an X11
        // session under a desktop that also answers on D-Bus. Named rather than
        // numbered so `--status` and this agree on the vocabulary.
        if let Some(forced) = crate::settings::get("RECAST_LAYOUT_BACKEND") {
            let chosen = match forced.trim().to_lowercase().as_str() {
                "hyprland" => Some(Backend::Hyprland),
                "sway" => Some(Backend::Sway),
                "kde" => Some(Backend::Kde),
                "gnome" => Some(Backend::Gnome),
                "x11" => Some(Backend::X11),
                "none" | "off" => Some(Backend::None),
                _ => None,
            };
            match chosen {
                Some(b) => return Some(b),
                None => eprintln!(
                    "Unknown layout backend {forced:?} — expected one of \
                     hyprland, sway, kde, gnome, x11, none. Detecting instead."
                ),
            }
        }

        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let session = std::env::var("XDG_SESSION_TYPE").ok();
        let configured = |key| std::env::var_os(key).is_some_and(|value| !value.is_empty());
        let hyprland = hypr::available() || configured("HYPRLAND_INSTANCE_SIGNATURE");
        let sway = sway::available()
            || configured("SWAYSOCK")
            || (configured("I3SOCK") && session.as_deref() == Some("wayland"));
        auto_backend(
            &desktop,
            session.as_deref(),
            hyprland,
            sway,
            std::env::var_os("KDE_FULL_SESSION").is_some(),
            x11::available,
        )
    });
    (chosen, state.explicitly_disabled())
}

impl Backend {
    /// The layouts this session is configured with, in the order the session
    /// numbers them. `None` when the question could not be answered at all,
    /// which is different from an empty list.
    fn names(self) -> Option<Vec<String>> {
        match self {
            Backend::Hyprland => hypr::names(),
            Backend::Sway => sway::names(),
            Backend::Kde => kde::names(),
            Backend::Gnome => gnome::names(),
            Backend::X11 => x11::names(),
            Backend::None => None,
        }
    }

    /// The language of the layout that is live right now.
    fn current(self) -> Option<Language> {
        match self {
            // Hyprland reports the active keymap by name per device, which is
            // more direct than an index — and, unlike an index, it is right
            // even when a device has its own layout list.
            Backend::Hyprland => hypr::current(),
            Backend::Sway => sway::current(),
            Backend::Gnome if !gnome::uses_x11() => {
                let snapshot = super::desktop::request(serde_json::json!({"action":"layout"}))?;
                compatible_keymap(
                    snapshot["names"]
                        .get(snapshot["current"].as_u64()? as usize)?
                        .as_str()?,
                )
            }
            _ => {
                let names = self.names()?;
                let index = self.current_index()?;
                compatible_keymap(names.get(index)?)
            }
        }
    }

    fn current_index(self) -> Option<usize> {
        match self {
            Backend::Hyprland | Backend::Sway => None,
            Backend::Kde => kde::current_index(),
            Backend::Gnome => gnome::current_index(),
            Backend::X11 => x11::current_index(),
            Backend::None => None,
        }
    }

    /// Make the `index`th configured layout live. `false` if the request was
    /// refused; it says nothing about whether the switch has *landed* yet,
    /// which is what [`switch_layout_to`] polls for.
    fn set_index(self, index: usize) -> bool {
        match self {
            Backend::Hyprland => hypr::set_index(index),
            Backend::Sway => sway::set_index(index),
            Backend::Kde => kde::set_index(index),
            Backend::Gnome => gnome::set_index(index),
            Backend::X11 => x11::set_index(index),
            Backend::None => false,
        }
    }

    /// A stream that yields once every time the session changes the layout, or
    /// `None` when this backend has no way to say so and polling is all there
    /// is.
    ///
    /// Nothing about *which* layout is carried: the watcher asks in the ordinary
    /// way once it is told there is something to ask about. That keeps the
    /// per-backend part down to "recognise an interesting line", instead of four
    /// more payload formats to parse, and it is what moves the query off the
    /// thread a correction is waiting on.
    fn subscribe(self) -> Option<Signals> {
        match self {
            Backend::Hyprland => hypr::subscribe(),
            Backend::Sway => sway::subscribe(),
            Backend::Kde => kde::subscribe(),
            Backend::Gnome => gnome::subscribe(),
            // XKB does have a change event (`XkbStateNotify`), but this backend
            // already answers over a connection it keeps open, so the query it
            // would save costs a round trip rather than a process — the poll it
            // would replace is the cheap one.
            Backend::X11 | Backend::None => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Backend::Hyprland => "Hyprland (control socket)",
            Backend::Sway => "sway (i3 IPC socket)",
            Backend::Kde => "KDE Plasma (D-Bus)",
            Backend::Gnome if gnome::uses_x11() => "GNOME (live XKB group)",
            Backend::Gnome => "GNOME (optional ReCast Shell extension required on Wayland)",
            Backend::X11 => "X11 (XKB group)",
            Backend::None => "none — layout switching unavailable",
        }
    }
}

/// What `--status` says about layout switching here, and why it matters: on a
/// session with no backend the layout pipeline is off and nothing else says so.
pub fn describe_backend() -> String {
    let b = backend();
    match b.names() {
        Some(names) if !names.is_empty() => {
            let mut out = format!("{} — layouts: {}", b.label(), names.join(", "));
            if names
                .iter()
                .any(|name| language_of_keymap(name).is_some() && compatible_keymap(name).is_none())
            {
                out.push_str("  ! Unsupported keyboard variant: fixed mappings require standard US and Hebrew.");
            }
            if matches!(b, Backend::Gnome | Backend::Kde)
                && std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
            {
                out.push_str(if crate::settings::flag("RECAST_DESKTOP_HELPER", true) {
                    "  AT-SPI helper enabled; correction requires an accessible focused control."
                } else {
                    "  ! Focus unavailable: install AT-SPI/PyGObject and enable RECAST_DESKTOP_HELPER=1."
                });
            }
            if !super::has_layout_pair(&names) {
                out.push_str(
                    "  ! ReCast needs an English and a Hebrew layout configured; \
                     it can only switch between layouts you already have.",
                );
            }
            out
        }
        _ => b.label().to_string(),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The two shared operations
// ─────────────────────────────────────────────────────────────────────────────

/// Native window identity plus optional AT-SPI control identity for pending edits.
/// GNOME/KDE Wayland use the accessibility helper rather than querying XWayland.
#[derive(PartialEq)]
pub struct Focus {
    pub(crate) id: String,
    pub(crate) control: Option<String>,
    pub(crate) blocked: bool,
    pub app: Option<String>,
}

// A busy compositor costs a skipped correction, not a quarter-second capture stall.
const FOCUS_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(10);

pub fn focus_supported() -> bool {
    matches!(
        backend(),
        Backend::Hyprland | Backend::Sway | Backend::Gnome | Backend::Kde
    ) || std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland")
}

pub fn focused_target() -> Option<Focus> {
    // Pin the field at capture. Choosing it only when preparing the edit
    // could target a second field containing the very same word.
    let window = native_focused_target();
    if window.is_none() && matches!(backend(), Backend::Hyprland | Backend::Sway) {
        // A compositor timeout cannot establish the application identity
        // used for exclusions. Do not substitute a different identity.
        return None;
    }
    resolve_focus(window, super::desktop::focus())
}

fn resolve_focus(window: Option<Focus>, field: Option<Focus>) -> Option<Focus> {
    match (window, field) {
        (Some(mut window), Some(field)) => {
            window.control = Some(field.id);
            window.blocked = field.blocked;
            Some(window)
        }
        (window, field) => window.or(field),
    }
}

fn native_focused_target() -> Option<Focus> {
    match backend() {
        Backend::Hyprland => {
            let reply: serde_json::Value = serde_json::from_str(&hypr::request_with_timeout(
                "j/activewindow",
                FOCUS_TIMEOUT,
            )?)
            .ok()?;
            let id = reply.get("address")?.as_str()?;
            if id.is_empty() || id == "0x0" {
                return None;
            }
            Some(Focus {
                control: None,
                blocked: false,
                id: id.to_string(),
                app: reply
                    .get("class")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(str::to_string),
            })
        }
        Backend::Sway => sway::focused_target(),
        _ if std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland") => x11::focused_target(),
        _ => None,
    }
}

pub fn query_layout() -> Option<Language> {
    backend().current()
}

/// A virtual keyboard can keep a different group from the physical keyboard,
/// especially after reconnect or a per-device layout shortcut.
pub fn prepare_injector(lang: Language) -> bool {
    match backend() {
        Backend::Hyprland => hypr::prepare_injector(lang),
        Backend::Sway => sway::prepare_injector(lang),
        _ => super::fresh_layout() == Some(lang),
    }
}

fn injector_group(names: &[String], active: usize, lang: Language) -> Option<(usize, bool)> {
    let desired = names
        .iter()
        .position(|name| compatible_keymap(name) == Some(lang))?;
    Some((desired, active == desired))
}

pub fn switch_layout_to(lang: Language) -> LayoutSwitch {
    // Already on the requested layout. Nothing to send — and, unlike before,
    // this is reported as the success it is.
    if super::fresh_layout() == Some(lang) {
        return LayoutSwitch::AlreadyThere;
    }

    let backend = backend();
    // The index is looked up rather than assumed. `us,il` puts Hebrew at 1 and
    // `il,us,ru` puts it at 0; the old hardcoded 0/1 was right for exactly one
    // of those and switched a third of users into Russian.
    let Some(names) = backend.names() else {
        return LayoutSwitch::Failed;
    };
    let Some(index) = names
        .iter()
        .position(|n| compatible_keymap(n) == Some(lang))
    else {
        // The layout simply is not installed. Nothing to do about it here, and
        // nothing to say about it every time either — the complaint belongs in
        // `--status`, which reports the configured list.
        return LayoutSwitch::Failed;
    };

    if !backend.set_index(index) {
        return LayoutSwitch::Failed;
    }

    // Then wait for it to actually be live. Accepting the command is not the
    // same as having applied it — measured at 0.3–0.9 ms apart on an idle
    // Hyprland — and `uinput` speaks keycodes, so a word injected inside that
    // gap is spelled out under the *old* layout and arrives as garbage. macOS
    // and Windows have polled for this all along; Linux fired and hoped, which
    // is why corrections involving a layout change failed intermittently.
    let gaps = crate::timing::injection();
    let start = Instant::now();
    loop {
        if query_layout() == Some(lang) {
            set_layout_cache(lang);
            return LayoutSwitch::Switched;
        }
        if !crate::timing::pause_for_poll(start, gaps.layout_confirm, gaps.layout_poll) {
            return LayoutSwitch::Failed;
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Watching for a layout change, instead of asking whether there has been one
// ─────────────────────────────────────────────────────────────────────────────

/// A stream of "the layout just changed" signals. Blocking: the thread reading
/// one has nothing else to do.
type Signals = Box<dyn Iterator<Item = ()> + Send>;

/// Follow the session's own layout-change notifications and keep the cache
/// current, so a correction never has to ask.
///
/// This is the other half of [`crate::layout::invalidate`], and the more
/// general one: the hotkey guess catches the user pressing a key combination,
/// while this catches every change however it was made — a click in the tray, a
/// `swaymsg` from a script, another application's own switch.
///
/// It also takes the *cost* off the correction path. GNOME and KDE answer
/// through a subprocess, so a cache miss at the end of a word used to mean a
/// fork and an exec before the word could be corrected; now the fork happens
/// here, on a thread nobody is waiting on, and only when something has actually
/// changed.
///
/// Disconnected notification sources are reopened with a capped backoff. A
/// failed refresh also clears the old answer, including when the user selects
/// a third language. The ordinary cache remains the fallback between retries.
pub fn spawn_watcher() {
    let spawned = std::thread::Builder::new()
        .name("recast-layout".into())
        .spawn(watch_forever);
    if spawned.is_err() {
        eprintln!("Could not start the layout watcher — layout changes will be picked up within 300 ms instead.");
    }
}

fn watch_forever() {
    let mut retry = Duration::from_secs(1);
    loop {
        let (backend, disabled) = backend_state();
        if matches!(backend, Backend::X11 | Backend::Gnome) || disabled {
            return;
        }
        if let Some(signals) = backend.subscribe() {
            // Reconnecting can miss the change that closed the old stream.
            let _ = super::fresh_layout();
            for () in signals {
                retry = Duration::from_secs(1);
                let _ = super::fresh_layout();
            }
        }
        super::invalidate();
        std::thread::sleep(retry);
        retry = (retry * 2).min(Duration::from_secs(5));
    }
}

/// A signal stream built out of lines of text, which is what three of the four
/// sources are: two of them a subprocess's stdout, one a compositor socket.
struct Lines<R> {
    reader: R,
    line: String,
    /// Whether a line means the layout changed. The rest are the other traffic
    /// on the same stream — a `gdbus monitor` reports every signal the
    /// destination emits, and Hyprland's event socket carries thirty-odd event
    /// kinds we have no interest in.
    interesting: fn(&str) -> bool,
    /// The process behind `lines`, when there is one, kept alive as long as it
    /// is being read.
    _child: Option<std::process::Child>,
}

impl<R: std::io::BufRead> Iterator for Lines<R> {
    type Item = ();

    fn next(&mut self) -> Option<()> {
        loop {
            // A read error ends the stream rather than spinning on it: the
            // socket is gone, or the child died, and neither gets better by
            // being read again.
            use std::io::{BufRead, Read};
            const MAX_LINE: u64 = 1024 * 1024;
            self.line.clear();
            let n = self
                .reader
                .by_ref()
                .take(MAX_LINE + 1)
                .read_line(&mut self.line)
                .ok()?;
            if n == 0 || n as u64 > MAX_LINE {
                return None;
            }
            if (self.interesting)(self.line.trim_end_matches(['\r', '\n'])) {
                return Some(());
            }
        }
    }
}

impl<R> Drop for Lines<R> {
    fn drop(&mut self) {
        if let Some(child) = self._child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl<R: std::io::BufRead + Send + 'static> Lines<R> {
    fn stream(
        reader: R,
        interesting: fn(&str) -> bool,
        child: Option<std::process::Child>,
    ) -> Signals {
        Box::new(Lines {
            reader,
            line: String::new(),
            interesting,
            _child: child,
        })
    }
}

/// Start `bin args…` with its stdout piped, for the two backends whose
/// notifications come from a command rather than a socket.
///
/// stderr goes to `/dev/null`: this is a best-effort background watch, and a
/// client complaining on a session without the service would otherwise print
/// into whatever the daemon's stderr happens to be.
fn watch_command(bin: &str, args: &[&str], interesting: fn(&str) -> bool) -> Option<Signals> {
    let mut child = std::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    Some(Lines::stream(
        std::io::BufReader::new(stdout),
        interesting,
        Some(child),
    ))
}

/// Bound one-shot layout queries and switches, including pipe reads. Monitor
/// processes use watch_command instead because their lifetime is intentional.
fn command_output(command: &mut std::process::Command) -> Option<String> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_millis(100);
    const MAX_OUTPUT: usize = 1024 * 1024;
    let deadline = Instant::now() + TIMEOUT;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let result = (|| {
        let mut stdout = child.stdout.take()?;
        fcntl(stdout.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).ok()?;
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        let mut eof = false;
        loop {
            if Instant::now() >= deadline {
                return None;
            }
            match stdout.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(n) => {
                    if bytes.len() + n > MAX_OUTPUT {
                        return None;
                    }
                    bytes.extend_from_slice(&buffer[..n]);
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
            if let Some(status) = child.try_wait().ok()? {
                if !status.success() {
                    return None;
                }
                if eof {
                    return String::from_utf8(bytes).ok();
                }
            }
            if eof {
                // A process may close stdout before exiting.
                std::thread::sleep(Duration::from_millis(1));
            } else {
                super::reply::wait_ready(&stdout, nix::poll::PollFlags::POLLIN, deadline)?;
            }
        }
    })();
    if result.is_none() {
        // Kill the process group too: descendants may keep stdout open.
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(child.id() as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = child.wait();
    }
    result
}

/// A full Unix listener queue can block connect before any I/O timeout
/// applies. On Linux a nonblocking Unix connect then returns EAGAIN.
/// Drop the socket and let the normal backend retry policy handle it.
fn connect_compositor(path: &std::path::Path) -> Option<std::os::unix::net::UnixStream> {
    use nix::sys::socket::{connect, socket, AddressFamily, SockFlag, SockType, UnixAddr};
    use std::os::fd::AsRawFd;

    let address = UnixAddr::new(path).ok()?;
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
        None,
    )
    .ok()?;
    connect(fd.as_raw_fd(), &address).ok()?;
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(false).ok()?;
    Some(stream)
}

#[test]
fn full_compositor_queue_declines_without_waiting_for_accept() {
    use std::os::unix::net::UnixListener;
    let path = std::env::temp_dir().join(format!("recast-queue-{}", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    nix::sys::socket::listen(&listener, 0).unwrap();
    let first = connect_compositor(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn({
        let path = path.clone();
        move || tx.send(connect_compositor(&path).is_none()).unwrap()
    });
    let declined = rx.recv_timeout(std::time::Duration::from_secs(2));
    drop(listener);
    drop(first);
    std::fs::remove_file(path).unwrap();
    worker.join().unwrap();
    assert_eq!(declined, Ok(true));
}

/// Our own injector, which must never be mistaken for a keyboard the user
/// types on: it carries a layout list of its own, and reading the layout off it
/// means reporting the state of a device nobody has touched. A wrong reading
/// here is worse than none — `switch_layout_to` skips the switch when it
/// believes the layout is already right, and the correction then types itself
/// out under the layout that was actually live.
const INJECTOR: &str = "recast-injector";

// ─────────────────────────────────────────────────────────────────────────────
// Hyprland — the control socket
// ─────────────────────────────────────────────────────────────────────────────

/// Talk to Hyprland over its control socket instead of spawning `hyprctl`.
///
/// `hyprctl` is a small C++ program whose entire job is to write the command to
/// this socket and print the reply. Shelling out to it cost a fork, an exec, a
/// dynamic link and a wait — measured at **6.3 ms per call** against **0.11 ms**
/// for the socket, a 57× difference — and a correction that changes layout
/// makes two such calls. That was the single largest cost in the retype path,
/// larger than every injection gap in `crate::timing` put together.
///
/// It also removes a dependency on `hyprctl` being installed and on `PATH` for
/// whatever session started the daemon.
mod hypr {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::Instant;

    use super::{language_of_keymap, Language, INJECTOR};

    /// A wedged compositor must not wedge the injection thread with it: this
    /// runs on the thread a correction is waiting on.
    const IO_TIMEOUT: Duration = Duration::from_millis(250);

    fn socket_path() -> Option<PathBuf> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        // Do not cache a missing socket: the daemon can start before Hyprland
        // creates it. Recheck both supported locations on each connection.
        let runtime = std::env::var("XDG_RUNTIME_DIR").ok().map(PathBuf::from);
        [
            runtime.map(|r| r.join("hypr").join(&sig).join(".socket.sock")),
            Some(PathBuf::from("/tmp/hypr").join(&sig).join(".socket.sock")),
        ]
        .into_iter()
        .flatten()
        .find(|p| p.exists())
    }

    /// Send one command and return the reply, or `None` if this is not a
    /// Hyprland session or the socket would not answer.
    pub fn request(command: &str) -> Option<String> {
        request_with_timeout(command, IO_TIMEOUT)
    }

    pub fn request_with_timeout(command: &str, timeout: Duration) -> Option<String> {
        request_on(
            super::connect_compositor(&socket_path()?)?,
            command,
            timeout,
        )
    }

    fn request_on(mut stream: UnixStream, command: &str, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        stream.set_write_timeout(Some(timeout)).ok()?;
        stream.write_all(command.as_bytes()).ok()?;
        super::super::reply::Reply(&stream, deadline).text(1024 * 1024)
    }

    #[test]
    fn stalled_focus_socket_returns_without_waiting_for_the_layout_timeout() {
        for timeout in [IO_TIMEOUT, super::FOCUS_TIMEOUT] {
            let (client, _server) = UnixStream::pair().unwrap();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::spawn(move || {
                let start = std::time::Instant::now();
                let reply = request_on(client, "j/activewindow", timeout);
                tx.send((reply, start.elapsed())).unwrap();
            });
            let (reply, elapsed) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(reply.is_none());
            eprintln!("stalled focus socket with {timeout:?} timeout: {elapsed:?}");
            worker.join().unwrap();
        }
    }

    /// Whether this session is one we can drive at all.
    pub fn available() -> bool {
        socket_path().is_some()
    }

    fn devices() -> Option<String> {
        match request("j/devices") {
            Some(reply) => Some(reply),
            // The socket refused. Fall back to the subprocess so a setup that
            // only has `hyprctl` still works.
            None => {
                super::command_output(std::process::Command::new("hyprctl").args(["devices", "-j"]))
            }
        }
    }

    /// Each keyboard block of a `j/devices` reply, in order, with our own
    /// injector left out.
    ///
    /// Decode the array before selecting devices: braces and escaped quotes
    /// inside names are text, and other device arrays are not keyboards.
    fn keyboards(devices_json: &str) -> Option<impl Iterator<Item = serde_json::Value>> {
        let mut reply: serde_json::Value = serde_json::from_str(devices_json).ok()?;
        let keyboards = reply.get_mut("keyboards")?.as_array_mut()?;
        Some(
            std::mem::take(keyboards)
                .into_iter()
                .filter(|block| block.get("name").and_then(|v| v.as_str()) != Some(INJECTOR))
                .filter(|block| {
                    block.get("active_keymap").and_then(|v| v.as_str()) != Some(INJECTOR)
                }),
        )
    }

    /// Choose one keyboard for both the live layout and its configured list.
    /// Input methods can mark their virtual keyboard as `main` while retaining
    /// a different layout. Prefer physical keyboards, then those configured for
    /// both supported languages; keep virtual-only sessions usable as a fallback.
    fn preferred_keyboard(devices_json: &str) -> Option<serde_json::Value> {
        keyboards(devices_json)?
            .filter(|block| {
                ["layout", "active_keymap"].iter().any(|field| {
                    block
                        .get(*field)
                        .and_then(|v| v.as_str())
                        .is_some_and(|value| !value.trim().is_empty())
                })
            })
            .max_by_key(|block| {
                let name = block
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                let virtual_keyboard =
                    name.contains("virtual") || name.contains("fcitx") || name.contains("ibus");
                let layout = block.get("layout").and_then(|v| v.as_str()).unwrap_or("");
                let english = layout
                    .split(',')
                    .any(|name| language_of_keymap(name) == Some(Language::English));
                let hebrew = layout
                    .split(',')
                    .any(|name| language_of_keymap(name) == Some(Language::Hebrew));
                let main = block.get("main").and_then(|v| v.as_bool()) == Some(true);
                (
                    !virtual_keyboard,
                    english && hebrew,
                    main,
                    layout.split(',').count(),
                )
            })
    }

    /// The selected keyboard's actual layout, including `None` for a third
    /// language rather than another device's unrelated supported layout.
    pub fn parse_layout(devices_json: &str) -> Option<Language> {
        preferred_keyboard(devices_json)?
            .get("active_keymap")?
            .as_str()
            .and_then(super::compatible_keymap)
    }

    /// The configured layout list, as the comma-separated xkb codes Hyprland
    /// reports per device (`"layout": "us,il"`).
    ///
    /// Taken from the same device as `parse_layout`, keeping the reported
    /// current layout and language-index lookup anchored to one keyboard.
    pub fn parse_names(devices_json: &str) -> Option<Vec<String>> {
        let keyboard = preferred_keyboard(devices_json)?;
        Some(super::with_variants(
            keyboard.get("layout")?.as_str()?,
            keyboard
                .get("variant")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        ))
    }

    pub fn current() -> Option<Language> {
        parse_layout(&devices()?)
    }

    pub fn names() -> Option<Vec<String>> {
        parse_names(&devices()?)
    }

    /// Whether an event-socket line is a layout change on a keyboard the user
    /// types on.
    ///
    /// The line is `activelayout>>KEYBOARD,LAYOUT`, and our own injector emits
    /// one of these every time a correction switches the layout — which is a
    /// change we made rather than one to react to, and already in the cache.
    pub fn is_layout_event(line: &str) -> bool {
        line.starts_with("activelayout>>") && !line.contains(INJECTOR)
    }

    /// Hyprland's second socket, which pushes events rather than answering
    /// questions. Same directory as the control socket, so it is found by the
    /// same probe.
    pub fn subscribe() -> Option<super::Signals> {
        let path = socket_path()?.parent()?.join(".socket2.sock");
        // No read timeout, unlike `request`: waiting is the whole job here, and
        // a timeout would end the stream on the first quiet quarter-second.
        let stream = super::connect_compositor(&path)?;
        Some(super::Lines::stream(
            std::io::BufReader::new(stream),
            is_layout_event,
            None,
        ))
    }

    fn injector_state(json: &str, lang: Language) -> Option<(usize, bool)> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let keyboard = value["keyboards"]
            .as_array()?
            .iter()
            .find(|keyboard| keyboard["name"].as_str() == Some(INJECTOR))?;
        let names = super::with_variants(
            keyboard["layout"].as_str()?,
            keyboard["variant"].as_str().unwrap_or(""),
        );
        let desired = names
            .iter()
            .position(|name| super::compatible_keymap(name) == Some(lang))?;
        // Older Hyprland releases expose the active keymap name without a
        // numeric group. Use that native answer rather than disabling replay.
        let ready = if let Some(name) = keyboard["active_keymap"].as_str() {
            super::compatible_keymap(name) == Some(lang)
        } else {
            usize::try_from(keyboard["active_layout_index"].as_u64()?).ok()? == desired
        };
        Some((desired, ready))
    }

    #[cfg(test)]
    #[test]
    fn compositor_injector_does_not_replace_the_physical_layout() {
        let json = r#"{"keyboards":[{"name":"physical","layout":"us","active_keymap":"English (US)"},{"name":"virtual-native","layout":"recast-injector","active_keymap":"recast-injector","main":true}]}"#;
        assert_eq!(parse_layout(json), Some(Language::English));
        assert_eq!(parse_names(json), Some(vec!["us".into()]));
    }

    #[cfg(test)]
    #[test]
    fn injector_uses_its_own_layout_order_and_group() {
        let json = r#"{"keyboards":[{"name":"physical","layout":"us,il","active_layout_index":1},{"name":"recast-injector","layout":"il,us","active_layout_index":1}]}"#;
        assert_eq!(injector_state(json, Language::Hebrew), Some((0, false)));
        assert_eq!(injector_state(json, Language::English), Some((1, true)));
        let older = r#"{"keyboards":[{"name":"recast-injector","layout":"il,us","active_keymap":"English (US)"}]}"#;
        assert_eq!(injector_state(older, Language::Hebrew), Some((0, false)));
        assert_eq!(injector_state(older, Language::English), Some((1, true)));
        assert_eq!(injector_state("{}", Language::English), None);
    }

    pub fn prepare_injector(lang: Language) -> bool {
        let Some((index, ready)) = devices().and_then(|json| injector_state(&json, lang)) else {
            return false;
        };
        if ready {
            return true;
        }
        if request(&format!("/switchxkblayout {INJECTOR} {index}"))
            .is_none_or(|reply| reply.trim() != "ok")
        {
            return false;
        }
        let gaps = crate::timing::injection();
        let start = Instant::now();
        loop {
            if devices()
                .and_then(|json| injector_state(&json, lang))
                .is_some_and(|(_, ready)| ready)
            {
                return true;
            }
            if !crate::timing::pause_for_poll(start, gaps.layout_confirm, gaps.layout_poll) {
                return false;
            }
        }
    }

    pub fn set_index(index: usize) -> bool {
        if available() {
            // Hyprland answers "ok" and nothing else on success.
            return request(&format!("/switchxkblayout all {index}"))
                .is_some_and(|reply| reply.trim() == "ok");
        }
        super::command_output(std::process::Command::new("hyprctl").args([
            "switchxkblayout",
            "all",
            &index.to_string(),
        ]))
        .is_some()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// sway — the i3 IPC socket
// ─────────────────────────────────────────────────────────────────────────────

/// sway (and anything else speaking i3's IPC) over `$SWAYSOCK`.
///
/// The protocol is small enough to speak directly, and worth speaking directly
/// for the same reason Hyprland's is: `swaymsg` is a process launch per query,
/// on the thread a correction is waiting on. A message is the six bytes
/// `i3-ipc`, a little-endian payload length, a little-endian type, then the
/// payload; the reply has the same shape.
mod sway {
    use crate::types::Language;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::Instant;

    use super::INJECTOR;

    const MAGIC: &[u8; 6] = b"i3-ipc";
    const RUN_COMMAND: u32 = 0;
    const SUBSCRIBE: u32 = 2;
    const GET_INPUTS: u32 = 100;
    const IO_TIMEOUT: Duration = Duration::from_millis(250);
    const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;

    fn socket_path() -> Option<PathBuf> {
        // Recheck availability so an initial startup race is recoverable.
        let sock = std::env::var("SWAYSOCK")
            .or_else(|_| std::env::var("I3SOCK"))
            .ok()?;
        let path = PathBuf::from(sock);
        path.exists().then_some(path)
    }

    pub fn available() -> bool {
        socket_path().is_some()
    }

    fn send(stream: &mut UnixStream, kind: u32, payload: &str) -> Option<()> {
        let mut message = Vec::with_capacity(14 + payload.len());
        message.extend_from_slice(MAGIC);
        message.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
        message.extend_from_slice(&kind.to_ne_bytes());
        message.extend_from_slice(payload.as_bytes());
        stream.write_all(&message).ok()
    }

    /// Read one whole message off the stream.
    ///
    /// The header is fixed-width and the length in it is what says how much more
    /// to read — a `read_to_string` here would block until sway closed the
    /// connection, which it does not do between messages. Shared with the event
    /// stream, where that property is the point rather than a hazard.
    fn recv(stream: &mut impl Read) -> Option<String> {
        let mut header = [0u8; 14];
        stream.read_exact(&mut header).ok()?;
        if &header[..6] != MAGIC {
            return None;
        }
        let len = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
        if len > MAX_REPLY_BYTES {
            return None;
        }
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).ok()?;
        String::from_utf8(body).ok()
    }

    #[test]
    fn oversized_replies_are_rejected_without_consuming_the_body() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let header = |len: u32| {
            [
                MAGIC.as_slice(),
                &len.to_ne_bytes(),
                &GET_INPUTS.to_ne_bytes(),
            ]
            .concat()
        };
        server
            .write_all(&header(MAX_REPLY_BYTES as u32 + 1))
            .unwrap();
        server.write_all(&header(2)).unwrap();
        server.write_all(b"[]").unwrap();
        server.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(recv(&mut client), None);
        assert_eq!(recv(&mut client).as_deref(), Some("[]"));
    }

    fn request(kind: u32, payload: &str) -> Option<String> {
        request_with_timeout(kind, payload, IO_TIMEOUT)
    }

    fn request_with_timeout(kind: u32, payload: &str, timeout: Duration) -> Option<String> {
        let mut stream = super::connect_compositor(&socket_path()?)?;
        let deadline = Instant::now() + timeout;
        stream.set_write_timeout(Some(timeout)).ok()?;
        send(&mut stream, kind, payload)?;
        recv(&mut super::super::reply::Reply(&stream, deadline))
    }

    fn succeeded(reply: &serde_json::Value) -> bool {
        reply.get("success").and_then(serde_json::Value::as_bool) == Some(true)
    }

    fn command_succeeded(reply: &str) -> bool {
        serde_json::from_str::<Vec<serde_json::Value>>(reply)
            .is_ok_and(|results| !results.is_empty() && results.iter().all(succeeded))
    }

    #[test]
    fn command_success_requires_every_result_to_succeed() {
        assert!(command_succeeded("[{\n \"success\" : true\n}]"));
        for reply in [
            r#"[{"success":true},{"success":false}]"#,
            r#"[{"debug":{"success":true}}]"#,
            r#"{"success":true}"#,
            "[]",
        ] {
            assert!(!command_succeeded(reply), "{reply}");
        }
    }

    pub fn focused_target() -> Option<super::Focus> {
        fn focused(node: &serde_json::Value) -> Option<super::Focus> {
            if node.get("focused").and_then(|v| v.as_bool()) == Some(true) {
                return Some(super::Focus {
                    control: None,
                    blocked: false,
                    id: node.get("id")?.as_u64()?.to_string(),
                    app: node
                        .get("app_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| node.get("window_properties")?.get("class")?.as_str())
                        .filter(|v| !v.is_empty())
                        .map(str::to_string),
                });
            }
            ["nodes", "floating_nodes"]
                .into_iter()
                .filter_map(|key| node.get(key)?.as_array())
                .flatten()
                .find_map(focused)
        }
        let tree =
            serde_json::from_str(&request_with_timeout(4, "", super::FOCUS_TIMEOUT)?).ok()?;
        focused(&tree)
    }

    /// Use a separate connection for input events. Once subscribed, wait for
    /// events with no idle timeout.
    pub fn subscribe() -> Option<super::Signals> {
        let stream = super::connect_compositor(&socket_path()?)?;
        Some(Box::new(subscribe_on(stream, IO_TIMEOUT)?))
    }

    fn subscribe_on(mut stream: UnixStream, timeout: Duration) -> Option<Events> {
        let deadline = Instant::now() + timeout;
        stream.set_write_timeout(Some(timeout)).ok()?;
        send(&mut stream, SUBSCRIBE, "[\"input\"]")?;
        // sway replies to the subscription itself before any event; reading it
        // here keeps the iterator's messages aligned with actual events.
        let reply =
            serde_json::from_str(&recv(&mut super::super::reply::Reply(&stream, deadline))?)
                .ok()?;
        if !succeeded(&reply) {
            return None;
        }
        // An idle event stream is healthy once its subscription is confirmed.
        stream.set_read_timeout(None).ok()?;
        Some(Events { stream })
    }

    #[test]
    fn subscription_only_waits_indefinitely_after_acknowledgment() {
        let (client, _silent_server) = UnixStream::pair().unwrap();
        let (done, wait) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(subscribe_on(client, Duration::from_millis(20)).is_none())
                .unwrap();
        });
        assert!(wait.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();

        let (client, mut server) = UnixStream::pair().unwrap();
        send(&mut server, SUBSCRIBE, r#"{"success" : true}"#).unwrap();
        let events = subscribe_on(client, IO_TIMEOUT).unwrap();
        assert_eq!(events.stream.read_timeout().unwrap(), None);
    }

    /// Input events, narrowed to the ones that are layout changes.
    ///
    /// Everything about a keyboard or a pointer arrives on this subscription —
    /// devices added and removed, pointer settings, key repeat rates — and the
    /// payload names which it is.
    struct Events {
        stream: UnixStream,
    }

    impl Iterator for Events {
        type Item = ();

        fn next(&mut self) -> Option<()> {
            loop {
                let body = recv(&mut self.stream)?;
                if body.contains("xkb_layout") {
                    return Some(());
                }
            }
        }
    }

    /// The keyboard entries of a `GET_INPUTS` reply, our own injector left out.
    fn keyboards(inputs_json: &str) -> Option<impl Iterator<Item = serde_json::Value>> {
        let inputs: Vec<serde_json::Value> = serde_json::from_str(inputs_json).ok()?;
        Some(
            inputs
                .into_iter()
                .filter(|block| block.get("type").and_then(|v| v.as_str()) == Some("keyboard"))
                .filter(|block| block.get("identifier").and_then(|v| v.as_str()) != Some(INJECTOR))
                .filter(|block| block.get("name").and_then(|v| v.as_str()) != Some(INJECTOR))
                .filter(|block| {
                    !block
                        .get("xkb_layout_names")
                        .and_then(|v| v.as_array())
                        .is_some_and(|names| {
                            names.iter().any(|name| name.as_str() == Some(INJECTOR))
                        })
                }),
        )
    }

    fn preferred_keyboard(inputs_json: &str) -> Option<(Vec<String>, serde_json::Value)> {
        keyboards(inputs_json)?
            .filter_map(|block| {
                let names: Option<Vec<String>> = block
                    .get("xkb_layout_names")?
                    .as_array()?
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned))
                    .collect();
                Some((names?, block))
            })
            .max_by_key(|(names, _)| names.len())
    }

    /// The configured layouts, from the keyboard that lists the most of them —
    /// a virtual device with a single-layout list must not be what decides
    /// Hebrew is unavailable.
    pub fn parse_names(inputs_json: &str) -> Option<Vec<String>> {
        preferred_keyboard(inputs_json).map(|(names, _)| names)
    }

    /// Which layout is live, as an index into [`parse_names`].
    ///
    /// Read off the same keyboard the names came from: a device with its own
    /// shorter list indexes into that list, not into this one.
    #[cfg(test)]
    pub fn parse_index(inputs_json: &str) -> Option<usize> {
        let (names, block) = preferred_keyboard(inputs_json)?;
        active_index(&block).filter(|&index| index < names.len())
    }

    fn active_index(block: &serde_json::Value) -> Option<usize> {
        block
            .get("xkb_active_layout_index")?
            .as_u64()?
            .try_into()
            .ok()
    }

    pub(super) fn parse_layout(inputs_json: &str) -> Option<Language> {
        let (names, block) = preferred_keyboard(inputs_json)?;
        super::compatible_keymap(names.get(active_index(&block)?)?)
    }

    fn inputs() -> Option<String> {
        request(GET_INPUTS, "")
    }

    pub fn names() -> Option<Vec<String>> {
        parse_names(&inputs()?)
    }

    pub fn current() -> Option<Language> {
        parse_layout(&inputs()?)
    }

    fn injector_state(json: &str, lang: Language) -> Option<(String, usize, bool)> {
        let values: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
        let keyboard = values
            .iter()
            .find(|keyboard| keyboard["name"].as_str() == Some(INJECTOR))?;
        let names: Vec<String> = keyboard["xkb_layout_names"]
            .as_array()?
            .iter()
            .map(|name| name.as_str().map(str::to_owned))
            .collect::<Option<_>>()?;
        let active = keyboard["xkb_active_layout_index"]
            .as_u64()?
            .try_into()
            .ok()?;
        let (index, ready) = super::injector_group(&names, active, lang)?;
        Some((keyboard["identifier"].as_str()?.to_owned(), index, ready))
    }

    #[cfg(test)]
    #[test]
    fn compositor_injector_does_not_replace_the_physical_layout() {
        let json = r#"[{"type":"keyboard","name":"physical","xkb_layout_names":["English (US)"],"xkb_active_layout_index":0},{"type":"keyboard","name":"virtual-native","xkb_layout_names":["recast-injector"],"xkb_active_layout_index":0}]"#;
        assert_eq!(parse_names(json), Some(vec!["English (US)".into()]));
        assert_eq!(parse_index(json), Some(0));
    }

    #[cfg(test)]
    #[test]
    fn injector_uses_its_own_layout_order_and_group() {
        let json = r#"[{"name":"physical","xkb_layout_names":["English (US)","Hebrew"],"xkb_active_layout_index":1},{"name":"recast-injector","identifier":"0:0:recast-injector","xkb_layout_names":["Hebrew","English (US)"],"xkb_active_layout_index":1}]"#;
        assert_eq!(
            injector_state(json, Language::Hebrew),
            Some(("0:0:recast-injector".into(), 0, false))
        );
        assert_eq!(
            injector_state(json, Language::English),
            Some(("0:0:recast-injector".into(), 1, true))
        );
        assert_eq!(injector_state("[]", Language::English), None);
    }

    pub fn prepare_injector(lang: Language) -> bool {
        let Some((id, index, ready)) = inputs().and_then(|json| injector_state(&json, lang)) else {
            return false;
        };
        if ready {
            return true;
        }
        // JSON quoting also escapes command separators inside a quoted sway selector.
        let selector = serde_json::to_string(&id).ok();
        let Some(selector) = selector else {
            return false;
        };
        let Some(reply) = request(
            RUN_COMMAND,
            &format!("input {selector} xkb_switch_layout {index}"),
        ) else {
            return false;
        };
        if !command_succeeded(&reply) {
            return false;
        }
        let gaps = crate::timing::injection();
        let start = Instant::now();
        loop {
            if inputs()
                .and_then(|json| injector_state(&json, lang))
                .is_some_and(|(_, _, ready)| ready)
            {
                return true;
            }
            if !crate::timing::pause_for_poll(start, gaps.layout_confirm, gaps.layout_poll) {
                return false;
            }
        }
    }

    pub fn set_index(index: usize) -> bool {
        // `type:keyboard` rather than a device identifier: sway applies it to
        // every keyboard, which is what "switch the layout" means to a user
        // with a laptop keyboard and an external one plugged in.
        let reply = request(
            RUN_COMMAND,
            &format!("input type:keyboard xkb_switch_layout {index}"),
        );
        reply.is_some_and(|reply| command_succeeded(&reply))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// KDE Plasma — org.kde.KeyboardLayouts over D-Bus
// ─────────────────────────────────────────────────────────────────────────────

/// KDE keeps its layout state behind `org.kde.KeyboardLayouts` on the session
/// bus, which is the only way to drive it under Plasma Wayland and the correct
/// way under Plasma X11 (setting the XKB group directly works until KWin's own
/// layout policy sets it back).
///
/// Reached through whichever D-Bus command-line client is installed rather than
/// by speaking D-Bus: the wire protocol needs a SASL handshake and a type
/// system, which is a large amount of code to reach two methods. `gdbus` ships
/// with GLib, `busctl` with systemd, `qdbus` with Qt — a Plasma session has at
/// least one, in practice all three.
mod kde {
    use std::process::Command;
    use std::sync::OnceLock;

    /// The first D-Bus client on this system that can call a method, found once.
    fn client() -> Option<&'static (&'static str, Style)> {
        static CLIENT: OnceLock<Option<(&'static str, Style)>> = OnceLock::new();
        CLIENT
            .get_or_init(|| {
                for (bin, style) in [
                    ("gdbus", Style::Gdbus),
                    ("busctl", Style::Busctl),
                    ("qdbus6", Style::Qdbus),
                    ("qdbus", Style::Qdbus),
                ] {
                    if client_available(bin, style) {
                        return Some((bin, style));
                    }
                }
                None
            })
            .as_ref()
    }

    #[derive(Clone, Copy)]
    pub enum Style {
        Gdbus,
        Busctl,
        Qdbus,
    }

    pub(super) fn client_available(bin: &str, style: Style) -> bool {
        let argument = match style {
            Style::Gdbus => "help",
            Style::Busctl | Style::Qdbus => "--version",
        };
        super::command_output(Command::new(bin).arg(argument)).is_some()
    }

    /// Call one method on `/Layouts` and return stdout, whatever client is
    /// available. Arguments are only ever a single unsigned integer here, which
    /// is why this takes one rather than a general argument list.
    fn call(method: &str, arg: Option<usize>) -> Option<String> {
        let (bin, style) = *client()?;
        call_with_client(bin, style, method, arg)
    }

    pub(super) fn call_with_client(
        bin: &str,
        style: Style,
        method: &str,
        arg: Option<usize>,
    ) -> Option<String> {
        let mut cmd = Command::new(bin);
        match style {
            Style::Gdbus => {
                cmd.args([
                    "call",
                    "--session",
                    "--dest",
                    "org.kde.keyboard",
                    "--object-path",
                    "/Layouts",
                    "--method",
                    &format!("org.kde.KeyboardLayouts.{method}"),
                ]);
                if let Some(n) = arg {
                    cmd.arg(format!("{n}"));
                }
            }
            Style::Busctl => {
                cmd.args([
                    "--user",
                    "call",
                    "org.kde.keyboard",
                    "/Layouts",
                    "org.kde.KeyboardLayouts",
                    method,
                ]);
                match arg {
                    Some(n) => {
                        cmd.args(["u", &n.to_string()]);
                    }
                    None => {
                        cmd.arg("");
                    }
                }
            }
            Style::Qdbus => {
                // Qt cannot print the a(sss) reply in its default scalar mode.
                if method == "getLayoutsList" {
                    cmd.arg("--literal");
                }
                cmd.args([
                    "org.kde.keyboard",
                    "/Layouts",
                    &format!("org.kde.KeyboardLayouts.{method}"),
                ]);
                if let Some(n) = arg {
                    cmd.arg(n.to_string());
                }
            }
        }
        super::command_output(&mut cmd)
    }

    /// The display names out of a `getLayoutsList` reply.
    ///
    /// Each entry is a `(shortName, displayName, longName)` triple —
    /// `('us', '', 'English (US)')`. Keep the long name including variants. A short code cannot distinguish
    /// a localized standard layout from a localized Dvorak/Colemak variant.
    /// The short name is missing on some entries, and the display name is a
    /// user-defined badge rather than a language identifier. Every
    /// client's output is quoted differently, so the shared shape is what is
    /// parsed: quoted strings in order, three per layout.
    pub fn parse_names(reply: &str) -> Option<Vec<String>> {
        let quoted = quoted_strings(reply)?;
        (quoted.len() >= 3 && quoted.len().is_multiple_of(3))
            .then(|| quoted.chunks(3).map(|t| t[2].clone()).collect())
    }

    /// Every quoted string in a reply, in order, single or double quotes.
    fn quoted_strings(reply: &str) -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut chars = reply.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\'' && c != '"' {
                continue;
            }
            let mut value = String::new();
            let mut closed = false;
            while let Some(inner) = chars.next() {
                if inner == c {
                    closed = true;
                    break;
                }
                if inner == '\\' {
                    // Both GVariant and Qt quote backslashes and delimiters.
                    // An escaped quote belongs to this field, not the next one.
                    match chars.next()? {
                        quote @ ('\'' | '"' | '\\') => value.push(quote),
                        'n' => value.push('\n'),
                        'r' => value.push('\r'),
                        't' => value.push('\t'),
                        other => {
                            value.push('\\');
                            value.push(other);
                        }
                    }
                } else {
                    value.push(inner);
                }
            }
            if !closed {
                return None;
            }
            out.push(value);
        }
        Some(out)
    }

    /// The first bare integer in a reply — `(uint32 1,)`, `u 1`, or `1`.
    pub fn parse_index(reply: &str) -> Option<usize> {
        reply
            .split(|c: char| !c.is_ascii_digit())
            .find(|t| !t.is_empty())
            .and_then(|t| t.parse().ok())
    }

    pub fn names() -> Option<Vec<String>> {
        parse_names(&call("getLayoutsList", None)?)
    }

    /// Plasma emits `layoutChanged` on the same interface it answers questions
    /// on, so the change can be followed instead of polled for.
    ///
    /// `gdbus` only. `busctl` and `qdbus` can both call a method, which is why
    /// they are accepted above, but neither prints a signal stream in a shape
    /// worth parsing — and a session that has one of them and not gdbus simply
    /// keeps the cache it had before.
    pub fn subscribe() -> Option<super::Signals> {
        let (bin, style) = *client()?;
        if !matches!(style, Style::Gdbus) {
            return None;
        }
        super::watch_command(
            bin,
            &["monitor", "--session", "--dest", "org.kde.keyboard"],
            |line| line.contains("layoutChanged"),
        )
    }

    pub fn current_index() -> Option<usize> {
        // `getLayout` returns the index; `uint32` in the reply would be read as
        // the number by a naive scan, which is why the type prefix is stripped
        // before the digits are looked for.
        let reply = call("getLayout", None)?;
        parse_index(&reply.replace("uint32", " ").replace("u32", " "))
    }

    pub fn set_index(index: usize) -> bool {
        // `setLayout` answers with a boolean; anything that is not an explicit
        // false is taken as accepted, since the poll in `switch_layout_to` is
        // what actually decides whether it landed.
        call("setLayout", Some(index)).is_some_and(|r| !r.contains("false"))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// GNOME — live XKB on X11; configured sources for diagnostics on Wayland
// ─────────────────────────────────────────────────────────────────────────────

/// GSettings `current` is deprecated and ignored, and `mru-sources` can lag
/// non-interactive/per-window changes. Neither can confirm a live layout.
/// XKB is authoritative only in an explicitly identified X11 session; native
/// Wayland has no supported Shell API for this and must decline layout edits.
mod gnome {
    use std::process::Command;

    fn get(key: &str) -> Option<String> {
        super::command_output(Command::new("gsettings").args([
            "get",
            "org.gnome.desktop.input-sources",
            key,
        ]))
    }

    /// The xkb codes out of a `sources` reply.
    ///
    /// The value is `[('xkb', 'us'), ('xkb', 'il')]`, and an IBus entry —
    /// `('ibus', 'mozc-jp')` — is a real input source that is not an xkb layout.
    /// Keep the full configured list for diagnostics; an IBus entry does not
    /// identify the compositor's live XKB group.
    pub fn parse_names(reply: &str) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for pair in reply.split("('").skip(1) {
            let inner: Vec<&str> = pair.split('\'').collect();
            // ["xkb", ", ", "us", ...] — the source's own code is the third.
            if let Some(code) = inner.get(2) {
                out.push(code.to_string());
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn names() -> Option<Vec<String>> {
        if uses_x11() {
            // Names and indices must describe the same live XKB group list.
            super::x11::names()
        } else {
            // Configuration is useful for --status, but never confirms a switch.
            super::super::desktop::request(serde_json::json!({"action":"layout"}))
                .and_then(|v| {
                    v["names"]
                        .as_array()?
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .or_else(|| parse_names(&get("sources")?))
        }
    }

    pub fn subscribe() -> Option<super::Signals> {
        None
    }

    pub fn current_index() -> Option<usize> {
        if uses_x11() {
            super::x11::current_index()
        } else {
            super::super::desktop::request(serde_json::json!({"action":"layout"}))?["current"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
        }
    }

    pub fn set_index(index: usize) -> bool {
        if uses_x11() {
            super::x11::set_index(index)
        } else {
            super::super::desktop::request(serde_json::json!({"action":"switch","index":index}))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }
    }

    pub(super) fn uses_x11() -> bool {
        std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("x11")
    }

    #[cfg(test)]
    pub(super) fn on_x11<T>(session: Option<&str>, query: impl FnOnce() -> Option<T>) -> Option<T> {
        (session == Some("x11")).then(query).flatten()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// X11 — the XKB group
// ─────────────────────────────────────────────────────────────────────────────

/// Any X11 session, whatever is drawing the windows.
///
/// This is the backend that covers the long tail: i3, xfce, MATE, Cinnamon,
/// openbox, and anything else that leaves the keymap to the X server. The group
/// is read and set with two Xlib calls, so it costs a round trip rather than a
/// process, and the layout list comes out of the `_XKB_RULES_NAMES` property on
/// the root window — the same place `setxkbmap -query` reads it from.
///
/// `libX11` is loaded with `dlopen` rather than linked. Linking it would make
/// the binary refuse to start on a pure Wayland system that has no X libraries
/// installed, to provide a backend such a system cannot use anyway.
mod x11 {
    use std::ffi::{c_char, c_int, c_long, c_ulong, c_void, CString};
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::sync::{Mutex, OnceLock};

    use nix::libc::{dlclose, dlopen, dlsym, RTLD_LAZY};

    /// `XkbUseCoreKbd` — the keyboard the group applies to.
    const XKB_USE_CORE_KBD: u32 = 0x0100;

    type Display = c_void;
    type Window = c_ulong;
    type Atom = c_ulong;
    type Bool = c_int;

    #[repr(C)]
    struct XErrorEvent {
        event_type: c_int,
        display: *mut Display,
        resource_id: c_ulong,
        serial: c_ulong,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }

    type XErrorHandler = unsafe extern "C" fn(*mut Display, *mut XErrorEvent) -> c_int;
    type XSetErrorHandlerFn = unsafe extern "C" fn(Option<XErrorHandler>) -> XErrorHandler;

    struct ErrorState {
        display: AtomicPtr<Display>,
        bad_window: AtomicBool,
        previous: OnceLock<XErrorHandler>,
    }

    impl ErrorState {
        const fn new() -> Self {
            Self {
                display: AtomicPtr::new(std::ptr::null_mut()),
                bad_window: AtomicBool::new(false),
                previous: OnceLock::new(),
            }
        }

        unsafe fn handle(&self, display: *mut Display, event: *mut XErrorEvent) -> c_int {
            const BAD_WINDOW: u8 = 3;
            if !display.is_null()
                && display == self.display.load(Ordering::Acquire)
                && !event.is_null()
                && (*event).error_code == BAD_WINDOW
            {
                self.bad_window.store(true, Ordering::Release);
                return 0;
            }
            // Xlib's handler is process-wide. Forward every other error,
            // including errors from the control window's separate connection.
            // XSetErrorHandler does not dispatch errors itself; another thread
            // can only race the short interval before its return is published.
            let previous = loop {
                if let Some(previous) = self.previous.get() {
                    break previous;
                }
                std::hint::spin_loop();
            };
            previous(display, event)
        }
    }

    static ERRORS: ErrorState = ErrorState::new();

    unsafe extern "C" fn handle_error(display: *mut Display, event: *mut XErrorEvent) -> c_int {
        ERRORS.handle(display, event)
    }

    /// The subset of `XkbStateRec` up to the field this needs. Xlib writes the
    /// whole struct, so the buffer handed to it has to be the whole size — the
    /// tail is padding here rather than a struct nobody reads.
    #[repr(C)]
    #[derive(Default)]
    struct XkbState {
        group: u8,
        locked_group: u8,
        base_group: u16,
        latched_group: u16,
        mods: u8,
        base_mods: u8,
        latched_mods: u8,
        locked_mods: u8,
        compat_state: u8,
        grab_mods: u8,
        compat_grab_mods: u8,
        lookup_mods: u8,
        compat_lookup_mods: u8,
        ptr_buttons: u16,
        // Xlib's struct is longer than the fields above; the padding keeps the
        // write inside our allocation.
        _tail: [u8; 16],
    }

    // Named individually because `dlsym` hands back a `void*` and the cast to a
    // function pointer has to state the signature it is casting to — an
    // unannotated `transmute` here would compile whatever the symbol's real
    // shape, and be wrong at the call rather than at the cast.
    type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut Display;
    type XDefaultRootWindowFn = unsafe extern "C" fn(*mut Display) -> Window;
    type XInternAtomFn = unsafe extern "C" fn(*mut Display, *const c_char, Bool) -> Atom;
    type XGetWindowPropertyFn = unsafe extern "C" fn(
        *mut Display,
        Window,
        Atom,
        c_long,
        c_long,
        Bool,
        Atom,
        *mut Atom,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut u8,
    ) -> c_int;
    type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type XkbGetStateFn = unsafe extern "C" fn(*mut Display, u32, *mut XkbState) -> c_int;
    type XkbLockGroupFn = unsafe extern "C" fn(*mut Display, u32, u32) -> Bool;
    type XGetInputFocusFn = unsafe extern "C" fn(*mut Display, *mut Window, *mut c_int) -> c_int;
    type XQueryTreeFn = unsafe extern "C" fn(
        *mut Display,
        Window,
        *mut Window,
        *mut Window,
        *mut *mut Window,
        *mut u32,
    ) -> c_int;
    type XFlushFn = unsafe extern "C" fn(*mut Display) -> c_int;

    struct Lib {
        set_error_handler: XSetErrorHandlerFn,
        open_display: XOpenDisplayFn,
        default_root_window: XDefaultRootWindowFn,
        intern_atom: XInternAtomFn,
        get_window_property: XGetWindowPropertyFn,
        free: XFreeFn,
        xkb_get_state: XkbGetStateFn,
        xkb_lock_group: XkbLockGroupFn,
        flush: XFlushFn,
        get_input_focus: XGetInputFocusFn,
        query_tree: XQueryTreeFn,
    }

    /// The X connection, opened once and kept. `Display*` is not thread-safe,
    /// so it lives behind a mutex; the calls under it are microseconds.
    struct Conn {
        lib: Lib,
        display: *mut Display,
    }

    // The pointer is only ever dereferenced through the Mutex below, which is
    // what makes the Xlib calls serialised — the requirement Xlib actually has.
    unsafe impl Send for Conn {}

    fn conn() -> Option<&'static Mutex<Conn>> {
        static CONN: OnceLock<Mutex<Conn>> = OnceLock::new();
        static ATTEMPTED: Mutex<Option<super::Instant>> = Mutex::new(None);
        if let Some(connection) = CONN.get() {
            return Some(connection);
        }
        // The X server may not accept connections yet during session startup.
        // Serialize and throttle retries without retaining a failed connection.
        let mut attempted = ATTEMPTED.lock().ok()?;
        if let Some(connection) = CONN.get() {
            return Some(connection);
        }
        let now = super::Instant::now();
        if attempted.is_some_and(|last| now.duration_since(last) < super::BACKEND_RETRY) {
            return None;
        }
        *attempted = Some(now);
        let connection = (|| unsafe {
            // No DISPLAY means no X server to talk to, and dlopen'ing the
            // library to find that out would be work for nothing.
            std::env::var("DISPLAY").ok()?;
            let name = CString::new("libX11.so.6").ok()?;
            let mut handle = dlopen(name.as_ptr(), RTLD_LAZY);
            if handle.is_null() {
                // Some distributions ship only the unversioned development
                // symlink; it is the same library.
                let alt = CString::new("libX11.so").ok()?;
                handle = dlopen(alt.as_ptr(), RTLD_LAZY);
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let s = CString::new($name).ok()?;
                    let p = dlsym(handle, s.as_ptr());
                    if p.is_null() {
                        dlclose(handle);
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            let lib = Lib {
                set_error_handler: sym!("XSetErrorHandler", XSetErrorHandlerFn),
                open_display: sym!("XOpenDisplay", XOpenDisplayFn),
                default_root_window: sym!("XDefaultRootWindow", XDefaultRootWindowFn),
                intern_atom: sym!("XInternAtom", XInternAtomFn),
                get_window_property: sym!("XGetWindowProperty", XGetWindowPropertyFn),
                free: sym!("XFree", XFreeFn),
                xkb_get_state: sym!("XkbGetState", XkbGetStateFn),
                xkb_lock_group: sym!("XkbLockGroup", XkbLockGroupFn),
                flush: sym!("XFlush", XFlushFn),
                get_input_focus: sym!("XGetInputFocus", XGetInputFocusFn),
                query_tree: sym!("XQueryTree", XQueryTreeFn),
            };
            let display = (lib.open_display)(std::ptr::null());
            if display.is_null() {
                dlclose(handle);
                return None;
            }
            ERRORS.display.store(display, Ordering::Release);
            let previous = (lib.set_error_handler)(Some(handle_error));
            let _ = ERRORS.previous.set(previous);
            Some(Mutex::new(Conn { lib, display }))
        })()?;
        let _ = CONN.set(connection);
        CONN.get()
    }

    pub fn available() -> bool {
        conn().is_some()
    }

    pub fn focused_target() -> Option<super::Focus> {
        let c = conn()?.lock().ok()?;
        ERRORS.bad_window.store(false, Ordering::Release);
        let mut window = 0;
        let mut revert = 0;
        unsafe {
            (c.lib.get_input_focus)(c.display, &mut window, &mut revert);
        }
        // None and PointerRoot do not identify a text target.
        if window <= 1 {
            return None;
        }
        let app = window_class(&c, window).ok()?;
        if ERRORS.bad_window.swap(false, Ordering::AcqRel) {
            return None;
        }
        Some(super::Focus {
            control: None,
            blocked: false,
            id: window.to_string(),
            app,
        })
    }

    /// Child controls often have no WM_CLASS; walk to their owning window.
    fn window_class(c: &Conn, mut window: Window) -> Result<Option<String>, ()> {
        unsafe {
            let name = CString::new("WM_CLASS").map_err(|_| ())?;
            let atom = (c.lib.intern_atom)(c.display, name.as_ptr(), 1);
            if atom == 0 {
                return Ok(None);
            }
            for _ in 0..32 {
                let (mut actual_type, mut format, mut count, mut remaining) = (0, 0, 0, 0);
                let mut data = std::ptr::null_mut();
                let status = (c.lib.get_window_property)(
                    c.display,
                    window,
                    atom,
                    0,
                    1024,
                    0,
                    0,
                    &mut actual_type,
                    &mut format,
                    &mut count,
                    &mut remaining,
                    &mut data,
                );
                let class = if status == 0 && format == 8 && !data.is_null() && remaining == 0 {
                    std::slice::from_raw_parts(data, count as usize)
                        .split(|b| *b == 0)
                        .nth(1)
                        .filter(|v| !v.is_empty())
                        .and_then(|v| std::str::from_utf8(v).ok())
                        .map(str::to_string)
                } else {
                    None
                };
                if !data.is_null() {
                    (c.lib.free)(data.cast());
                }
                // The GUI toolkit can replace Xlib's process-wide handler.
                // A failed property request must still invalidate this focus,
                // rather than look like a valid window with no application ID.
                if status != 0 {
                    return Err(());
                }
                if class.is_some() {
                    return Ok(class);
                }
                let (mut root, mut parent, mut count) = (0, 0, 0);
                let mut children = std::ptr::null_mut();
                let ok = (c.lib.query_tree)(
                    c.display,
                    window,
                    &mut root,
                    &mut parent,
                    &mut children,
                    &mut count,
                );
                if !children.is_null() {
                    (c.lib.free)(children.cast());
                }
                if ok == 0 {
                    return Err(());
                }
                if parent == 0 || parent == window {
                    return Ok(None);
                }
                window = parent;
            }
            Ok(None)
        }
    }

    /// The configured layouts, from `_XKB_RULES_NAMES` on the root window.
    ///
    /// The property is five NUL-separated strings — rules, model, layout,
    /// variant, options — and the third is the comma-separated layout list this
    /// wants. It is what `setxkbmap -query` prints, read without the process.
    pub fn names() -> Option<Vec<String>> {
        let guard = conn()?.lock().ok()?;
        let c = &*guard;
        unsafe {
            let prop = CString::new("_XKB_RULES_NAMES").ok()?;
            let atom = (c.lib.intern_atom)(c.display, prop.as_ptr(), 0);
            if atom == 0 {
                return None;
            }
            let root = (c.lib.default_root_window)(c.display);
            let mut actual_type: Atom = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut data: *mut u8 = std::ptr::null_mut();
            // 1024 32-bit words is far more than the property ever holds, and
            // asking for the whole thing at once avoids a second round trip to
            // read the remainder.
            let status = (c.lib.get_window_property)(
                c.display,
                root,
                atom,
                0,
                1024,
                0,
                0, // AnyPropertyType
                &mut actual_type,
                &mut actual_format,
                &mut nitems,
                &mut bytes_after,
                &mut data,
            );
            if status != 0 || data.is_null() || nitems == 0 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(data, nitems as usize);
            let fields: Vec<String> = bytes
                .split(|b| *b == 0)
                .map(|f| String::from_utf8_lossy(f).into_owned())
                .collect();
            (c.lib.free)(data as *mut c_void);
            // rules, model, layout, …
            let layouts = fields.get(2)?;
            let list =
                super::with_variants(layouts, fields.get(3).map(String::as_str).unwrap_or(""));
            (!list.is_empty()).then_some(list)
        }
    }

    pub fn current_index() -> Option<usize> {
        let guard = conn()?.lock().ok()?;
        let c = &*guard;
        unsafe {
            let mut state = XkbState::default();
            // Returns Success (0) on success, like the rest of Xlib.
            if (c.lib.xkb_get_state)(c.display, XKB_USE_CORE_KBD, &mut state) != 0 {
                return None;
            }
            Some(state.group as usize)
        }
    }

    pub fn set_index(index: usize) -> bool {
        let Some(lock) = conn() else { return false };
        let Ok(guard) = lock.lock() else { return false };
        let c = &*guard;
        unsafe {
            let ok = (c.lib.xkb_lock_group)(c.display, XKB_USE_CORE_KBD, index as u32) != 0;
            // Xlib buffers requests; without this the group changes whenever
            // something else happens to flush, which is not a timescale a
            // correction can wait on.
            (c.lib.flush)(c.display);
            ok
        }
    }

    #[cfg(test)]
    mod error_tests {
        use super::*;
        use std::sync::atomic::AtomicUsize;

        static FORWARDED: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn previous_handler(_: *mut Display, _: *mut XErrorEvent) -> c_int {
            FORWARDED.fetch_add(1, Ordering::SeqCst);
            7
        }

        #[test]
        fn disappearing_focus_is_nonfatal_without_swallowing_other_x11_errors() {
            let mut displays = [0u8; 2];
            let owned = displays.as_mut_ptr().cast();
            let other = unsafe { displays.as_mut_ptr().add(1).cast() };
            let state = ErrorState::new();
            state.display.store(owned, Ordering::Release);
            state.previous.set(previous_handler).unwrap();
            let mut event = XErrorEvent {
                event_type: 0,
                display: owned,
                resource_id: 42,
                serial: 1,
                error_code: 3,
                request_code: 20,
                minor_code: 0,
            };
            assert_eq!(unsafe { state.handle(owned, &mut event) }, 0);
            assert!(state.bad_window.swap(false, Ordering::AcqRel));
            assert_eq!(FORWARDED.load(Ordering::SeqCst), 0);

            // A control-window connection retains its existing error policy.
            assert_eq!(unsafe { state.handle(other, &mut event) }, 7);
            assert!(!state.bad_window.load(Ordering::Acquire));
            event.error_code = 2;
            assert_eq!(unsafe { state.handle(owned, &mut event) }, 7);
            assert!(!state.bad_window.load(Ordering::Acquire));
            assert_eq!(FORWARDED.load(Ordering::SeqCst), 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_window_field_switch_invalidates_matching_suffix() {
        let resolve = |id: &str| {
            let focus = |id: &str| Focus {
                control: None,
                blocked: false,
                id: id.into(),
                app: Some("editor".into()),
            };
            resolve_focus(Some(focus("window")), Some(focus(id)))
        };
        // Both controls contain "recieve ". A suffix check alone cannot
        // distinguish them after a programmatic focus change.
        assert!(resolve("a11y:session:1") == resolve("a11y:session:1"));
        assert!(resolve("a11y:session:1") != resolve("a11y:session:2"));
        let mut missing = resolve("a11y:session:1").unwrap();
        missing.control = None;
        assert!(Some(missing) != resolve("a11y:session:1"));
    }

    #[test]
    fn compositor_startup_hints_take_precedence_over_xwayland() {
        for (desktop, hyprland, sway, expected) in [
            ("Hyprland", false, false, Backend::Hyprland),
            ("sway", false, false, Backend::Sway),
            ("", true, false, Backend::Hyprland),
            ("", false, true, Backend::Sway),
        ] {
            assert_eq!(
                auto_backend(desktop, Some("wayland"), hyprland, sway, false, || {
                    panic!("XWayland must not override a known Wayland session")
                }),
                Some(expected)
            );
        }
        // An ordinary X11/i3 session retains the existing XKB fallback.
        for desktop in ["", "i3"] {
            assert_eq!(
                auto_backend(desktop, Some("x11"), false, false, false, || true),
                Some(Backend::X11)
            );
        }
        assert_eq!(auto_backend("", None, false, false, false, || false), None);
    }

    #[test]
    fn unsupported_wayland_sessions_never_probe_xwayland_as_a_layout_backend() {
        for desktop in ["", "river", "labwc", "niri"] {
            assert_eq!(
                auto_backend(desktop, Some("wayland"), false, false, false, || {
                    panic!("XWayland must not be probed for an unsupported Wayland session")
                }),
                None,
                "XWayland cannot confirm native Wayland layouts for {desktop:?}"
            );
        }
        // Missing session metadata retains the established X11 discovery path.
        assert_eq!(
            auto_backend("", None, false, false, false, || true),
            Some(Backend::X11)
        );
    }

    #[test]
    fn backend_discovery_retries_a_missing_session_then_retains_success() {
        let mut probe = BackendProbe {
            chosen: None,
            attempted: None,
        };
        let now = Instant::now();
        assert_eq!(probe.resolve(now, || None), Backend::None);
        assert!(
            !probe.explicitly_disabled(),
            "a watcher must keep retrying when automatic discovery has no session yet"
        );
        assert_eq!(
            probe.resolve(now + BACKEND_RETRY / 2, || panic!("probe retried too soon")),
            Backend::None
        );
        assert_eq!(
            probe.resolve(now + BACKEND_RETRY, || Some(Backend::Hyprland)),
            Backend::Hyprland
        );
        assert!(!probe.explicitly_disabled());
        assert_eq!(
            probe.resolve(now + BACKEND_RETRY * 10, || panic!("lost chosen backend")),
            Backend::Hyprland
        );
    }

    #[test]
    fn explicitly_disabled_backend_is_not_rediscovered() {
        let mut probe = BackendProbe {
            chosen: None,
            attempted: None,
        };
        let now = Instant::now();
        assert_eq!(probe.resolve(now, || Some(Backend::None)), Backend::None);
        assert!(
            probe.explicitly_disabled(),
            "an explicitly disabled backend must stop its watcher"
        );
        assert_eq!(
            probe.resolve(now + BACKEND_RETRY * 10, || panic!(
                "explicit off was ignored"
            )),
            Backend::None
        );
    }

    #[test]
    fn disconnected_notification_commands_are_stopped_and_reaped() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exec 1>&-; exec sleep 10"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = nix::unistd::Pid::from_raw(child.id() as i32);
        let reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut signals = Lines::stream(reader, |_| true, Some(child));
        assert_eq!(signals.next(), None);
        drop(signals);
        assert_eq!(
            nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG)),
            Err(nix::errno::Errno::ECHILD),
            "a disconnected watcher must not leave a child behind when reconnecting"
        );
    }

    #[test]
    fn signal_lines_reject_overflow_and_preserve_framing() {
        let mut bytes = b"ignored\nvalid\r\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 1024 * 1024 + 1));
        bytes.extend_from_slice(b"\nvalid\n");
        let mut signals = Lines::stream(std::io::Cursor::new(bytes), |line| line == "valid", None);
        assert_eq!(signals.next(), Some(()));
        assert_eq!(signals.next(), None);
    }

    #[test]
    fn layout_commands_capture_output_and_reap_timeouts() {
        use std::process::Command;
        assert_eq!(
            command_output(Command::new("sh").args(["-c", "printf layout"])),
            Some("layout".into())
        );
        assert!(command_output(Command::new("sh").args(["-c", "exit 1"])).is_none());
        let path = std::env::temp_dir().join(format!("recast-command-pid-{}", std::process::id()));
        let started = Instant::now();
        assert!(command_output(
            Command::new("sh")
                .args(["-c", "echo $$ > \"$1\"; exec sleep 10", "recast-test"])
                .arg(&path)
        )
        .is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let pid: i32 = std::fs::read_to_string(&path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            nix::sys::wait::waitpid(
                nix::unistd::Pid::from_raw(pid),
                Some(nix::sys::wait::WaitPidFlag::WNOHANG)
            ),
            Err(nix::errno::Errno::ECHILD),
            "timed-out child must already be reaped"
        );
        std::fs::remove_file(path).unwrap();
        assert!(
            command_output(Command::new("head").args(["-c", "1048577", "/dev/zero"])).is_none()
        );
    }

    // ── Hyprland ─────────────────────────────────────────────────────────────

    /// Trimmed from a real `j/devices` reply on a Hyprland session running
    /// fcitx5, which is where this bug was found: the keyboard flagged `main`
    /// is the input method's virtual one, and ReCast's own injector is in the
    /// list beside it.
    const DEVICES: &str = r#"{"mice": [], "keyboards": [
        {"address": "0x1", "name": "at-translated-set-2-keyboard", "rules": "",
         "model": "", "layout": "us,il", "variant": "", "options": "",
         "active_keymap": "Hebrew", "capsLock": false, "numLock": false, "main": false},
        {"address": "0x2", "name": "recast-injector", "rules": "",
         "model": "", "layout": "us", "variant": "", "options": "",
         "active_keymap": "English (US)", "capsLock": false, "numLock": false, "main": false},
        {"address": "0x3", "name": "hl-virtual-keyboard-fcitx5", "rules": "",
         "model": "", "layout": "us,il", "variant": "", "options": "",
         "active_keymap": "Hebrew", "capsLock": false, "numLock": false, "main": true}
    ], "tablets": []}"#;

    #[test]
    fn the_layout_comes_from_a_keyboard_someone_types_on() {
        assert_eq!(hypr::parse_layout(DEVICES), Some(Language::Hebrew));
    }

    #[test]
    fn hyprland_physical_keyboard_outranks_a_disagreeing_main_input_method() {
        let devices = r#"{"keyboards": [
            {"name": "at-keyboard", "layout": "il,us", "active_keymap": "Hebrew", "main": false},
            {"name": "hl-virtual-keyboard-fcitx5", "layout": "us,il,ru", "active_keymap": "English (US)", "main": true},
            {"name": "recast-injector", "layout": "us,il,ru,de", "active_keymap": "English (US)", "main": true}
        ]}"#;
        assert_eq!(hypr::parse_layout(devices), Some(Language::Hebrew));
        assert_eq!(
            hypr::parse_names(devices),
            Some(vec!["il".to_string(), "us".to_string()])
        );
        // The same selected physical device must remain authoritative when
        // its live language is unsupported instead of borrowing virtual English.
        assert_eq!(
            hypr::parse_layout(&devices.replace(
                "\"active_keymap\": \"Hebrew\"",
                "\"active_keymap\": \"Russian\""
            )),
            None
        );
    }

    #[test]
    fn compositor_json_strings_do_not_split_or_reclassify_keyboards() {
        for virtual_name in ["virtual-{fcitx5", "USB \"virtual-fcitx5\""] {
            let virtual_name = serde_json::to_string(virtual_name).unwrap();
            let devices = format!(
                r#"{{"keyboards":[
                    {{"name":"physical","layout":"us,il","active_keymap":"Hebrew","main":false}},
                    {{"name":{virtual_name},"layout":"us,il","active_keymap":"English (US)","main":true}}
                ]}}"#
            );
            serde_json::from_str::<serde_json::Value>(&devices).unwrap();
            assert_eq!(hypr::parse_layout(&devices), Some(Language::Hebrew));
            assert_eq!(
                hypr::parse_names(&devices),
                Some(vec!["us".into(), "il".into()])
            );
        }

        let inputs = r#"[
            {"identifier":"1:1:kbd","name":"physical","type":"keyboard",
             "xkb_layout_names":["English (US) {custom}","Hebrew"],"xkb_active_layout_index":1},
            {"identifier":"virtual","name":"virtual","type":"keyboard",
             "xkb_layout_names":["English (US)"],"xkb_active_layout_index":0}
        ]"#;
        serde_json::from_str::<serde_json::Value>(inputs).unwrap();
        assert_eq!(
            sway::parse_names(inputs),
            Some(vec!["English (US) {custom}".into(), "Hebrew".into()])
        );
        assert_eq!(sway::parse_index(inputs), Some(1));
    }

    #[test]
    fn hyprland_prefers_a_bilingual_physical_keyboard_and_keeps_virtual_fallback() {
        let devices = r#"{"keyboards": [
            {"name": "at-keyboard", "layout": "il,us", "active_keymap": "Hebrew", "main": false},
            {"name": "media-keyboard", "layout": "us", "active_keymap": "English (US)", "main": true}
        ]}"#;
        assert_eq!(hypr::parse_layout(devices), Some(Language::Hebrew));
        assert_eq!(
            hypr::parse_names(devices),
            Some(vec!["il".to_string(), "us".to_string()])
        );
        let virtual_only = r#"{"keyboards": [
            {"name": "recast-injector", "layout": "us,il,ru", "active_keymap": "English (US)", "main": true},
            {"name": "hl-virtual-keyboard-fcitx5", "layout": "us,il", "active_keymap": "Hebrew", "main": true}
        ]}"#;
        assert_eq!(hypr::parse_layout(virtual_only), Some(Language::Hebrew));
        assert_eq!(
            hypr::parse_names(virtual_only),
            Some(vec!["us".to_string(), "il".to_string()])
        );
    }

    #[test]
    fn hyprland_can_read_an_active_keymap_without_a_configured_layout_list() {
        let devices = r#"{"keyboards": [
            {"name": "at-keyboard", "active_keymap": "Hebrew", "main": true}
        ]}"#;
        assert_eq!(hypr::parse_layout(devices), Some(Language::Hebrew));
        assert_eq!(hypr::parse_names(devices), None);
    }

    #[test]
    fn our_own_injector_never_decides_the_answer() {
        // The injector says English while every real keyboard says Hebrew. If
        // it were allowed to win, `switch_layout_to` would believe a switch to
        // English was unnecessary and the correction would be typed out in
        // Hebrew — the intermittent garbage this was reported as.
        let only_injector_is_main = DEVICES
            .replace(
                r#""name": "recast-injector"#,
                r#""name": "recast-injector-x"#,
            )
            .replace(
                r#""name": "hl-virtual-keyboard-fcitx5", "rules": "",
         "model": "", "layout": "us,il", "variant": "", "options": "",
         "active_keymap": "Hebrew", "capsLock": false, "numLock": false, "main": true"#,
                r#""name": "recast-injector", "rules": "",
         "model": "", "layout": "us", "variant": "", "options": "",
         "active_keymap": "English (US)", "capsLock": false, "numLock": false, "main": true"#,
            );
        // With our injector as `main` and claiming English, the answer must
        // still come from the physical keyboard.
        assert_eq!(
            hypr::parse_layout(&only_injector_is_main),
            Some(Language::Hebrew)
        );
    }

    #[test]
    fn a_reply_with_nothing_recognizable_is_not_guessed_at() {
        assert_eq!(hypr::parse_layout("{}"), None);
        assert_eq!(hypr::parse_layout(r#"{"keyboards": []}"#), None);
    }

    /// The list the index is looked up in. Our injector carries a single-layout
    /// list of its own, and taking *that* as the configured set is what would
    /// make Hebrew unreachable — the failure the "longest list wins" rule is
    /// there to avoid.
    #[test]
    fn the_hyprland_layout_list_ignores_the_injectors_own() {
        assert_eq!(
            hypr::parse_names(DEVICES),
            Some(vec!["us".to_string(), "il".to_string()])
        );
    }

    #[test]
    fn only_a_layout_change_on_a_real_keyboard_wakes_the_watcher() {
        // The event socket carries every kind of event Hyprland emits; the
        // watcher re-queries on each signal, so anything else is a wasted query.
        assert!(hypr::is_layout_event(
            "activelayout>>at-translated-set-2-keyboard,Hebrew"
        ));
        assert!(!hypr::is_layout_event("workspace>>2"));
        assert!(!hypr::is_layout_event("openwindow>>a1b2,1,kitty,shell"));
        // Our own injector switching layouts is a change we just made, and it
        // is already in the cache.
        assert!(!hypr::is_layout_event(&format!(
            "activelayout>>{INJECTOR},Hebrew"
        )));
    }

    // ── sway ─────────────────────────────────────────────────────────────────

    /// Trimmed from a real `swaymsg -t get_inputs` reply.
    const INPUTS: &str = r#"[
      {"identifier": "1:1:AT_Translated_Set_2_keyboard", "name": "AT keyboard",
       "type": "keyboard", "xkb_active_layout_index": 1,
       "xkb_layout_names": ["English (US)", "Hebrew"],
       "xkb_active_layout_name": "Hebrew"},
      {"identifier": "recast-injector", "name": "recast-injector",
       "type": "keyboard", "xkb_active_layout_index": 0,
       "xkb_layout_names": ["English (US)"]},
      {"identifier": "2:2:mouse", "name": "a mouse", "type": "pointer"}
    ]"#;

    #[test]
    fn sway_reports_its_layouts_and_which_one_is_live() {
        assert_eq!(
            sway::parse_names(INPUTS),
            Some(vec!["English (US)".to_string(), "Hebrew".to_string()])
        );
        assert_eq!(sway::parse_index(INPUTS), Some(1));
        assert_eq!(sway::parse_layout(INPUTS), Some(Language::Hebrew));
        // Hotplug can change both the selected keyboard and its layout order.
        let after_hotplug = INPUTS
            .replace(
                r#""xkb_layout_names": ["English (US)", "Hebrew"]"#,
                r#""xkb_layout_names": ["Hebrew", "English (US)"]"#,
            )
            .replace(
                r#""xkb_active_layout_name": "Hebrew""#,
                r#""xkb_active_layout_name": "English (US)""#,
            );
        assert_eq!(sway::parse_layout(&after_hotplug), Some(Language::English));
    }

    #[test]
    fn the_swayd_injector_is_left_out_of_both_answers() {
        // It is a keyboard, it is first in nothing, and it claims one layout
        // and index 0 — exactly the shape that would answer both questions
        // wrongly if it were counted.
        let names = sway::parse_names(INPUTS).unwrap();
        assert_eq!(names.len(), 2, "the injector's single layout was counted");
    }

    // ── KDE ──────────────────────────────────────────────────────────────────

    #[test]
    fn kde_layout_names_come_out_of_any_clients_quoting() {
        // gdbus
        let gdbus = "([('us', '', 'English (US)'), ('il', '', 'Hebrew')],)";
        assert_eq!(
            kde::parse_names(gdbus),
            Some(vec!["English (US)".to_string(), "Hebrew".to_string()])
        );
        // busctl, which double-quotes and prefixes the count
        let busctl = r#"a(sss) 2 "us" "" "English (US)" "il" "" "Hebrew""#;
        assert_eq!(
            kde::parse_names(busctl),
            Some(vec!["English (US)".to_string(), "Hebrew".to_string()])
        );
    }

    #[test]
    fn kde_escaped_badges_do_not_change_layout_triples() {
        for reply in [
            r#"([('us', 'A\'B\\C', 'English (US)'), ('il', 'D"E', 'Hebrew')],)"#,
            r#"a(sss) 2 "us" "A\"B\\C" "English (US)" "il" "D'E" "Hebrew""#,
            r#"[Argument: a(sss) {[Argument: (sss) "us", "A\"B\\C", "English (US)"], [Argument: (sss) "il", "D'E", "Hebrew"]}]"#,
        ] {
            assert_eq!(
                kde::parse_names(reply),
                Some(vec!["English (US)".into(), "Hebrew".into()])
            );
        }
        assert_eq!(
            kde::parse_names(r#"'us' '' 'English (US)' 'il' '' 'Hebrew"#),
            None
        );
    }

    #[test]
    fn kde_reports_the_live_layout_as_an_index() {
        assert_eq!(
            kde::parse_index("(uint32 1,)".replace("uint32", " ").as_str()),
            Some(1)
        );
        assert_eq!(kde::parse_index("0"), Some(0));
    }

    #[test]
    fn kde_localized_names_keep_languages_and_third_layout_indices() {
        for reply in [
            "([('ru', 'us', 'Русский'), ('us', '', 'אנגלית (ארה״ב)'), ('il', '', 'עברית'), ('', '', 'Hebrew')],)",
            r#"a(sss) 4 "ru" "us" "Русский" "us" "" "אנגלית (ארה״ב)" "il" "" "עברית" "" "" "Hebrew""#,
            r#"[Argument: a(sss) {[Argument: (sss) "ru", "us", "Русский"], [Argument: (sss) "us", "", "אנגלית (ארה״ב)"], [Argument: (sss) "il", "", "עברית"], [Argument: (sss) "", "", "Hebrew"]}]"#,
        ] {
            let names = kde::parse_names(reply).unwrap();
            assert_eq!(names, ["Русский", "אנגלית (ארה״ב)", "עברית", "Hebrew"]);
            assert_eq!(language_of_keymap(&names[0]), None);
            assert_eq!(compatible_keymap(&names[1]), None);
            assert_eq!(compatible_keymap(&names[2]), None);
            assert_eq!(language_of_keymap(&names[3]), Some(Language::Hebrew));
        }
    }

    // ── GNOME ────────────────────────────────────────────────────────────────

    #[test]
    fn gnome_input_sources_keep_their_positions() {
        // An IBus entry is not an xkb layout, but it still occupies an index —
        // dropping it would shift every layout after it and switch the user to
        // the wrong one.
        let sources = "[('xkb', 'us'), ('ibus', 'mozc-jp'), ('xkb', 'il')]";
        let names = gnome::parse_names(sources).unwrap();
        assert_eq!(names, vec!["us", "mozc-jp", "il"]);
        assert_eq!(
            names
                .iter()
                .position(|n| language_of_keymap(n) == Some(Language::Hebrew)),
            Some(2),
            "Hebrew is at index 2, not 1"
        );
    }

    // ── shared ───────────────────────────────────────────────────────────────

    /// The bug the whole index lookup exists for.
    #[test]
    fn the_hebrew_index_is_looked_up_not_assumed() {
        let hebrew_first = ["il", "us"];
        let hebrew_third = ["us", "ru", "il"];
        let find = |list: &[&str], lang| {
            list.iter()
                .position(|n| language_of_keymap(n) == Some(lang))
        };
        assert_eq!(find(&hebrew_first, Language::Hebrew), Some(0));
        assert_eq!(find(&hebrew_third, Language::Hebrew), Some(2));
        // The old code sent `switchxkblayout all 1` in every one of these
        // cases, which on the third list is Russian.
        assert_eq!(find(&hebrew_third, Language::English), Some(0));
    }

    #[test]
    fn malformed_compositor_replies_cannot_supply_partial_layouts() {
        for devices in [
            "",
            "[]",
            r#"{"keyboards":null}"#,
            r#"{"keyboards":[{"name":"kbd","layout":"us,il","active_keymap":"Hebrew"}"#,
        ] {
            assert_eq!(hypr::parse_names(devices), None);
            assert_eq!(hypr::parse_layout(devices), None);
        }
        for inputs in [
            "",
            "{}",
            r#"[{"type":"keyboard","xkb_layout_names":["English (US)","Hebrew"],"xkb_active_layout_index":1}"#,
            r#"[{"type":"keyboard","xkb_layout_names":["us",1,"il"],"xkb_active_layout_index":1}]"#,
        ] {
            assert_eq!(sway::parse_names(inputs), None);
            assert_eq!(sway::parse_index(inputs), None);
        }
        // Never combine one keyboard's list with another keyboard's live index.
        for index in ["null", "3", "-1", "1.5"] {
            let inputs = format!(
                r#"[
                {{"type":"keyboard","name":"physical","xkb_layout_names":["English (US)","Hebrew"],"xkb_active_layout_index":{index}}},
                {{"type":"keyboard","name":"virtual","xkb_layout_names":["English (US)"],"xkb_active_layout_index":0}}
            ]"#
            );
            assert_eq!(
                sway::parse_names(&inputs),
                Some(vec!["English (US)".into(), "Hebrew".into()])
            );
            assert_eq!(sway::parse_index(&inputs), None);
        }
    }

    #[test]
    fn sway_layout_names_keep_json_delimiters_and_layout_indices() {
        let inputs = r#"[{"type":"keyboard","identifier":"kbd","name":"kbd",
            "xkb_layout_names":["English (US, intl., with dead keys)","Hebrew"],
            "xkb_active_layout_index":1}]"#;
        let names = sway::parse_names(inputs).unwrap();
        assert_eq!(names, ["English (US, intl., with dead keys)", "Hebrew"]);
        assert_eq!(sway::parse_index(inputs), Some(1));
        assert_eq!(
            language_of_keymap(&names[sway::parse_index(inputs).unwrap()]),
            Some(Language::Hebrew)
        );
        let quoted = r#"[{"type":"keyboard","xkb_layout_names":["name, with ] and \"quotes\"","il"],"xkb_active_layout_index":1}]"#;
        assert_eq!(
            sway::parse_names(quoted),
            Some(vec!["name, with ] and \"quotes\"".into(), "il".into()])
        );
        assert_eq!(sway::parse_index(quoted), Some(1));
    }

    #[test]
    fn kde_accepts_gdbus_with_its_supported_help_command() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("recast-gdbus-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("gdbus");
        // Match the real client's availability contract: --version is an error.
        std::fs::write(&bin, "#!/bin/sh\n[ \"$1\" = help ]\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(kde::client_available(
            bin.to_str().unwrap(),
            kde::Style::Gdbus
        ));
        assert!(!kde::client_available(
            bin.to_str().unwrap(),
            kde::Style::Busctl
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn kde_qdbus_reads_structured_layouts_without_changing_scalar_calls() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("recast-qdbus-call-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("qdbus6");
        // Qt requires --literal for a(sss); its default diagnostic still exits successfully.
        std::fs::write(
            &bin,
            r#"#!/bin/sh
literal=
if [ "$1" = --literal ]; then literal=yes; shift; fi
[ "$1" = org.kde.keyboard ] && [ "$2" = /Layouts ] || exit 64
case "$3" in
    org.kde.KeyboardLayouts.getLayoutsList)
        if [ "$literal" = yes ]; then
            printf '%s\n' '[Argument: a(sss) {[Argument: (sss) "us", "", "English (US)"], [Argument: (sss) "il", "", "Hebrew"]}]'
        else
            printf "%s\n" "qdbus: I don't know how to display an argument of type 'a(sss)', run with --literal."
        fi
        ;;
    org.kde.KeyboardLayouts.getLayout)
        [ -z "$literal" ] && [ "$#" = 3 ] || exit 65
        printf '1\n'
        ;;
    org.kde.KeyboardLayouts.setLayout)
        [ -z "$literal" ] && [ "$#" = 4 ] && [ "$4" = 1 ] || exit 66
        printf 'true\n'
        ;;
    *) exit 67 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let call = |method, arg| {
            kde::call_with_client(bin.to_str().unwrap(), kde::Style::Qdbus, method, arg)
                .expect("the fake client should accept the production command")
        };
        let names = kde::parse_names(&call("getLayoutsList", None));
        // Clean up before assertions so the failing regression leaves no executable behind.
        let index = kde::parse_index(&call("getLayout", None));
        let switched = call("setLayout", Some(1));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(names, Some(vec!["English (US)".into(), "Hebrew".into()]));
        assert_eq!(index, Some(1));
        assert_eq!(switched.trim(), "true");
    }

    #[test]
    fn gnome_never_uses_xwayland_or_saved_settings_to_confirm_a_layout() {
        for session in [Some("wayland"), Some("tty"), Some(""), None] {
            assert_eq!(
                gnome::on_x11(session, || -> Option<usize> {
                    panic!("unverified sessions must not query or change XWayland")
                }),
                None
            );
        }
        assert_eq!(gnome::on_x11(Some("x11"), || Some(2)), Some(2));
        assert_eq!(gnome::on_x11(Some("x11"), || None::<usize>), None);
    }

    /// Against the session that is actually running, when it is one we can
    /// drive. Skips otherwise — CI has no desktop — but on a developer's
    /// machine it is the only thing that checks the socket paths, the protocols
    /// and the parsers against reality rather than against fixtures.
    #[test]
    fn the_live_session_answers_if_there_is_one() {
        let b = backend();
        eprintln!("backend: {}", describe_backend());
        if b == Backend::None {
            eprintln!("no layout backend here — skipping the live check");
            return;
        }
        let names = b.names();
        assert!(
            names.as_ref().is_some_and(|n| !n.is_empty()),
            "{b:?} is available but reports no layouts"
        );
        // And the cached front door agrees with the raw read, when the session
        // is on a layout ReCast knows.
        if let Some(live) = b.current() {
            assert_eq!(query_layout(), Some(live));
        }
    }
}
