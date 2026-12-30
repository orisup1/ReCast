//! Deterministic editor traces. All input, focus and editor state is synthetic.
use super::*;

mod capture;
mod impossible_minute;
mod phrase_completion;

fn isolated() -> bool {
    const CHILD: &str = "RECAST_MOONSHOT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        ALLOW_LAYOUT_SWITCH.store(true, Ordering::SeqCst);
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
        .arg("--include-ignored")
        .env(CHILD, "1")
        .env_remove("RECAST_PREVIEW_TEST")
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{logs}\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !logs.contains("sentinelquartz")
            && !String::from_utf8_lossy(&output.stdout).contains("sentinelquartz"),
        "private input in diagnostics"
    );
    false
}

fn gate(slot: &Mutex<Option<FocusGate>>) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (ready, waiting) = mpsc::sync_channel(0);
    let (proceed, resume) = mpsc::channel();
    *slot.lock().unwrap() = Some(FocusGate {
        ready,
        proceed: resume,
    });
    (waiting, proceed)
}

fn reached(rx: &mpsc::Receiver<()>) {
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
}

#[test]
fn focus_departure_during_search_retires_old_actions() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("keyboard ");
    let (checking, resume) = gate(&CHECK_GATE);
    s.type_while_checking("recieve ");
    reached(&checking);
    FOCUS.store(5, Ordering::SeqCst); // another field in Editor
    resume.send(()).unwrap();
    s.checks_ready();
    FOCUS.store(1, Ordering::SeqCst);
    assert_eq!(s.text(), "keyboard recieve ");
    assert!(
        s.engine.lock().last_action.is_none(),
        "stale double-tap conversion"
    );
    assert_eq!(s.engine.lock().history.run(), Run::default());
    assert!(s.engine.lock().pending_learning.is_none());
    assert!(s.engine.lock().phrase.previous_word().is_none());
    assert!(s.engine.lock().word_checks.is_empty());
    assert!(s.engine.control.history().is_empty());
    s.type_text("recieve ");
    s.pending();
    s.finish();
    assert_eq!(s.text(), "keyboard recieve receive ");
}

fn capital(s: &Session, key: &str) {
    s.engine.key_press(Simulated::SHIFT_LEFT);
    s.type_while_checking(key);
    s.engine.key_release(Simulated::SHIFT_LEFT);
}

#[test]
fn bilingual_minute() {
    if !isolated() {
        return;
    }
    for burst in [false, true] {
        let s = Session::new();
        s.type_text("akuo ");
        s.pending();
        s.finish();
        assert_eq!(s.text(), "שלום ");
        assert_eq!(Simulated::current_layout(), Some(Language::Hebrew));
        s.type_text("guko ");
        assert_eq!(s.text(), "שלום עולם ");
        s.engine.key_press(Simulated::CTRL_LEFT);
        s.tap(' ');
        SIMULATED_LAYOUT.store(0, Ordering::SeqCst);
        s.engine.key_release(Simulated::CTRL_LEFT);
        capital(&s, "r");
        s.type_text("ecieve");
        capital(&s, "!");
        let (checking, resume) = gate(&CHECK_GATE);
        s.type_while_checking(" ");
        reached(&checking);
        if burst {
            capital(&s, "n");
        }
        resume.send(()).unwrap();
        s.pending();
        s.finish();
        if !burst {
            capital(&s, "n");
        }
        s.type_text("oa");
        assert_eq!(s.text(), "שלום עולם Receive! Noa");
        assert_eq!(s.engine.control.fixed_count(), 2);
        assert!(matches!(
            s.engine.lock().last_action,
            Some(LastAction::Fixed(_))
        ));
        s.type_text(" user_id https://example.org ");
        capital(&s, "z");
        s.type_text("eltvorn ");
        capital(&s, "m");
        s.type_text("ix");
        s.engine.key_press(Simulated::CTRL_LEFT);
        s.tap(Simulated::SHIFT_LEFT);
        SIMULATED_LAYOUT.store(1, Ordering::SeqCst);
        s.engine.key_release(Simulated::CTRL_LEFT);
        s.type_text("guko ");
        SIMULATED_LAYOUT.store(0, Ordering::SeqCst);
        s.type_text("to ");
        assert_eq!(
            s.text(),
            "שלום עולם Receive! Noa user_id https://example.org Zeltvorn Mixעולם to "
        );
        assert_eq!(s.engine.control.fixed_count(), 2);
        assert!(!matches!(
            s.engine.lock().last_action,
            Some(LastAction::Fixed(_))
        ));
    }
    let s = Session::new();
    s.type_text("recieve ");
    s.pending();
    s.finish();
    s.tap(Simulated::CTRL_LEFT);
    s.tap(Simulated::CTRL_LEFT);
    s.pending();
    s.finish();
    assert_eq!(s.text(), "recieve ");
    assert!(crate::complete::suppressed("recieve"));
    s.type_text("recieve keyb");
    s.tap(Simulated::SHIFT_RIGHT);
    s.pending();
    s.finish();
    assert_eq!(s.text(), "recieve recieve keyboard");
    assert_eq!(s.engine.control.undo_count(), 1);

    let terminal = Session::new();
    terminal.type_text("keyboad ");
    terminal.pending();
    terminal.type_text("\n");
    terminal.finish();
    assert_eq!(terminal.text(), "keyboad \n");
    assert_eq!(terminal.engine.control.fixed_count(), 0);
    assert!(terminal.engine.lock().last_action.is_none());
}

#[test]
fn privacy_boundaries_forget_synthetic_input() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.engine.control.live_log.start();
    crate::config::Config::update_live(|cfg| cfg.personal_enabled = true);
    *lock_forgiving(&s.engine.control.excluded_apps) = vec!["secret.exe".into()];
    FOCUS.store(2, Ordering::SeqCst);
    s.type_text("sentinelquartz ");
    FOCUS.store(1, Ordering::SeqCst);
    INPUT_ALLOWED.store(false, Ordering::SeqCst);
    s.type_text("sentinelquartz ");
    INPUT_ALLOWED.store(true, Ordering::SeqCst);
    s.engine.control.pause_for(Duration::from_secs(60));
    s.type_text("sentinelquartz ");
    assert!(s.engine.control.history().is_empty());
    assert!(s.engine.control.live_log.text().is_empty());
    assert!(s.engine.lock().tracked_text.is_empty());
    assert!(s.engine.lock().phrase.previous_word().is_none());
    assert!(s.engine.lock().pending_learning.is_none());
    assert!(s.engine.lock().last_action.is_none());
    assert!(crate::personal::personal_count("sentinelquartz").is_none());
    crate::personal::flush_pending();
    crate::config::Config::update_live(|cfg| cfg.personal_enabled = false);
    s.engine.control.resume();
    s.type_text(" keyboard ");
    crate::personal::flush_pending();
    assert!(!crate::complete::user_path("learned.txt").unwrap().exists());
    assert!(!crate::personal::data_dir().unwrap().exists());
}

#[test]
fn unconfirmed_write_never_retries_or_teaches() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.engine.injector.lose_ack.store(true, Ordering::SeqCst);
    s.type_text("recieve ");
    s.pending();
    s.finish();
    assert_eq!(s.text(), "receive ");
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 1);
    assert!(s.engine.lock().last_action.is_none());
    assert!(s.engine.lock().pending_learning.is_none());
    assert!(s.engine.control.history().is_empty());
    assert_eq!(
        *s.engine.control.last_check.lock().unwrap(),
        Some(crate::types::AutomaticCheck::Uncertain)
    );
    s.undo();
    assert!(!s.engine.lock().is_replacing);
}

#[test]
fn held_space_and_verified_suffix_boundaries() {
    if !isolated() {
        return;
    }
    for size in [0, 1, 31, 32, 33] {
        let s = Session::new();
        let suffix = "a".repeat(size);
        s.type_text("recieve");
        let (checking, resume) = gate(&CHECK_GATE);
        s.engine.key_press(' ');
        s.engine.injector.text.lock().unwrap().push(' ');
        reached(&checking);
        s.type_while_checking(&suffix);
        resume.send(()).unwrap();
        s.checks_ready();
        if size <= 32 {
            s.pending();
            s.finish();
            assert_eq!(s.text(), format!("receive {suffix}"));
            assert_eq!(s.engine.control.fixed_count(), 1);
        } else {
            assert_eq!(s.text(), format!("recieve {suffix}"));
            assert_eq!(s.engine.control.fixed_count(), 0);
            assert!(!s.engine.lock().is_replacing);
        }
        s.engine.key_release(' ');
    }
    let s = SessionWithPolicy::<false, false>::new();
    let (checking, resume) = gate(&CHECK_GATE);
    s.type_while_checking("recieve ");
    reached(&checking);
    s.type_while_checking("next");
    resume.send(()).unwrap();
    s.checks_ready();
    assert_eq!(s.text(), "recieve next");
    assert!(!s.engine.lock().is_replacing);
    assert_eq!(
        *s.engine.control.last_check.lock().unwrap(),
        Some(crate::types::AutomaticCheck::Unsupported)
    );
}

#[test]
#[ignore = "run alone in release mode, without physical input"]
fn benchmark_moonshot_delivery() {
    // Every gate includes channel hand-off. The final one fires after mutation,
    // before the fake editor returns; there is no compositor or paint here.
    let s = Session::new();
    for (label, trials, delay) in [("warm", 500usize, 0), ("slow-editor", 50, 10)] {
        let mut samples = [const { Vec::new() }; 6];
        for i in 0..trials {
            s.type_text("recieve");
            let (checking, search) = gate(&CHECK_GATE);
            let start = Instant::now();
            s.engine.key_press(' ');
            let capture = start.elapsed();
            s.engine.injector.text.lock().unwrap().push(' ');
            s.engine.key_release(' ');
            reached(&checking);
            let queued = start.elapsed();
            let (validating, validate) = gate(&FOCUS_GATE);
            search.send(()).unwrap();
            reached(&validating);
            let planned = start.elapsed();
            validate.send(()).unwrap();
            s.pending();
            let validated = start.elapsed();
            let (ack, done) = gate(&INJECT_RETURN_GATE);
            if delay != 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            s.proceed.send(()).unwrap();
            reached(&ack);
            let total = start.elapsed();
            done.send(()).unwrap();
            s.idle();
            s.checks_ready();
            assert_eq!(s.text(), "receive ");
            s.engine.injector.text.lock().unwrap().clear();
            s.engine.mouse_click();
            if i == 0 {
                eprintln!("{label} first {total:?}");
            }
            for (sample, time) in samples.iter_mut().zip([
                capture,
                queued,
                planned - queued,
                validated - planned,
                total - validated,
                total,
            ]) {
                sample.push(time);
            }
        }
        for (mut values, stage) in samples.into_iter().zip([
            "capture",
            "to-worker",
            "search",
            "validation",
            "editor",
            "total",
        ]) {
            values.sort_unstable();
            let percentile = |p: usize| values[(trials * p).div_ceil(100) - 1];
            eprintln!(
                "{label} {stage} n={trials} p50 {:?} p95 {:?} p99 {:?} max {:?}",
                percentile(50),
                percentile(95),
                percentile(99),
                values.last().unwrap()
            );
        }
    }
}

#[test]
fn permission_probe_does_not_block_cancellation() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("recieve");
    let (checking, resume) = gate(&PERMISSION_GATE);
    let engine = Arc::clone(&s.engine);
    let check = thread::spawn(move || {
        engine.word_finished(
            engine.lock(),
            ' ',
            false,
            Some(1),
            &crate::config::Config::global(),
        );
    });
    reached(&checking);
    let unlocked = s.engine.state.try_lock().is_ok();
    if unlocked {
        s.engine.mouse_click();
    }
    resume.send(()).unwrap();
    check.join().unwrap();
    assert!(unlocked, "input permission probe held the typing lock");
    assert!(s.engine.lock().word_checks.is_empty());
    assert!(!s.engine.lock().is_replacing);
}

#[test]
#[ignore = "run alone with the simulated editor in release mode"]
fn moonshot_continuation() {
    fn measure<const VERIFY: bool>(suffix: &str, hold: bool, trials: usize) {
        let s = SessionWithPolicy::<false, VERIFY>::new();
        let mut samples = Vec::new();
        for _ in 0..trials {
            s.type_text("recieve");
            let (checking, resume) = gate(&CHECK_GATE);
            let start = Instant::now();
            s.engine.key_press(' ');
            s.engine.injector.text.lock().unwrap().push(' ');
            if !hold {
                s.engine.key_release(' ');
            }
            reached(&checking);
            s.type_while_checking(suffix);
            resume.send(()).unwrap();
            if VERIFY {
                s.pending();
                let (ack, done) = gate(&INJECT_RETURN_GATE);
                s.proceed.send(()).unwrap();
                reached(&ack);
                samples.push(start.elapsed());
                done.send(()).unwrap();
                s.idle();
                assert_eq!(s.text(), format!("receive {suffix}"));
            } else {
                // Polling granularity makes this an upper bound on cancellation.
                s.checks_ready();
                samples.push(start.elapsed());
                assert_eq!(s.text(), format!("recieve {suffix}"));
                assert!(!s.engine.lock().is_replacing);
            }
            if hold {
                thread::sleep(Duration::from_millis(125).saturating_sub(start.elapsed()));
                s.engine.key_release(' ');
            }
            s.checks_ready();
            s.engine.injector.text.lock().unwrap().clear();
            s.engine.mouse_click();
        }
        samples.sort_unstable();
        let percentile = |p: usize| samples[(trials * p).div_ceil(100) - 1];
        eprintln!("verified={VERIFY} hold={hold} suffix={} n={trials} p50 {:?} p95 {:?} p99 {:?} max {:?}",suffix.len(),percentile(50),percentile(95),percentile(99),samples.last().unwrap());
        assert_eq!(
            s.engine.control.fixed_count() as usize,
            if VERIFY { trials } else { 0 }
        );
    }
    measure::<true>("next", false, 100);
    measure::<false>("next", false, 100);
    measure::<true>("", true, 8);
}

#[cfg(unix)]
#[test]
#[ignore = "run alone to sample an idle synthetic listener"]
fn moonshot_idle() {
    fn cpu_time() -> Duration {
        use nix::libc;
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: time points to writable storage of the native timespec type.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) },
            0
        );
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
    let s = Session::new();
    s.type_text("recieve ");
    s.pending();
    s.finish();
    s.checks_ready();
    let start = cpu_time();
    thread::sleep(Duration::from_secs(2));
    eprintln!(
        "idle process CPU over 2 s: {:?}, resident: {:?}",
        cpu_time() - start,
        crate::footprint::rss_bytes()
    );
    assert_eq!(s.text(), "receive ");
}

#[test]
fn protected_mid_word_input_never_teaches_timing() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("a");
    crate::config::Config::update_live(|cfg| cfg.personal_enabled = true);
    // No application rules and no pointer or navigation event. A protected
    // control takes focus in the middle of what looks like a single word.
    INPUT_ALLOWED.store(false, Ordering::SeqCst);
    s.type_text("sentinelquartz ");
    crate::personal::flush_pending();
    assert!(!crate::personal::data_dir()
        .unwrap()
        .join("profile.txt")
        .exists());
    assert!(s.engine.lock().tracked_text.is_empty());
}

#[test]
fn late_focus_reply_cannot_overwrite_a_new_window() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    let (checking, resume) = gate(&CHECK_GATE);
    s.type_while_checking("recieve ");
    reached(&checking);
    let (querying, answer) = gate(&FOCUS_GATE);
    resume.send(()).unwrap();
    reached(&querying);
    s.engine.mouse_click();
    FOCUS.store(2, Ordering::SeqCst);
    let old_window = std::mem::take(&mut *s.engine.injector.text.lock().unwrap());
    // The newer capture gets its focus reply first. Both fields have the
    // same typo. Only the new window’s own Space may trigger an edit.
    s.type_while_checking("recieve");
    answer.send(()).unwrap();
    s.checks_ready();
    assert_eq!(old_window, "recieve ");
    assert_eq!(s.text(), "recieve");
    assert_eq!(s.engine.lock().keys.len(), 7);
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 0);
    assert!(s.engine.lock().pending_learning.is_none());
    assert!(s.engine.control.history().is_empty());
    s.type_text(" ");
    s.pending();
    s.finish();
    assert_eq!(s.text(), "receive ");
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn burst_queue_is_bounded_and_enter_retires_every_waiting_word() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    let (checking, resume) = gate(&CHECK_GATE);
    s.type_while_checking("recieve ");
    reached(&checking);
    for n in 1..=48 {
        s.type_while_checking("to ");
        assert_eq!(s.engine.lock().word_checks.len(), n.min(32));
    }
    s.type_while_checking("\n");
    assert!(s.engine.lock().word_checks.is_empty());
    resume.send(()).unwrap();
    s.checks_ready();
    assert_eq!(s.text(), format!("recieve {}\n", "to ".repeat(48)));
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 0);
    assert!(s.engine.lock().last_action.is_none());
}

#[test]
fn smart_selection_uses_one_verified_edit_and_exact_undo() {
    if !isolated() {
        return;
    }
    crate::config::Config::update_live(|config| config.smart_selection = true);
    let prefix = "🙂 זֶה ";
    let original = "See akuo guko!\r\nשלום יקךךם";
    let converted = "See שלום עולם!\r\nשלום hello";
    let selection = |text: &str| Selection {
        start: prefix.encode_utf16().count() as isize,
        length: text.encode_utf16().count() as isize,
        text: text.to_owned(),
    };
    for (before, after) in [(original, converted), (converted, converted)] {
        let s = Session::new();
        *s.engine.injector.text.lock().unwrap() = format!("{prefix}{before} end");
        *SELECTION.lock().unwrap() = Some(selection(before));
        let rescue = || {
            s.tap(Simulated::CTRL_LEFT);
            s.tap(Simulated::CTRL_LEFT);
        };
        rescue();
        if before == after {
            s.idle();
            assert!(s.ready.try_recv().is_err());
            assert!(s.engine.lock().last_action.is_none());
        } else {
            s.pending();
            s.finish();
            assert_eq!(s.text(), format!("{prefix}{after} end"));
            assert_eq!(*SELECTION.lock().unwrap(), Some(selection(after)));
            // An undo must restore even if a rule now protects the source.
            crate::complete::suppress("akuo");
            rescue();
            s.pending();
            s.finish();
        }
        assert_eq!(s.text(), format!("{prefix}{before} end"));
        assert_eq!(*SELECTION.lock().unwrap(), Some(selection(before)));
        assert_eq!(SIMULATED_LAYOUT.load(Ordering::SeqCst), 0);
        assert!(s.engine.control.history().is_empty());
        assert_eq!(s.engine.control.fixed_count(), 0);
    }
}

#[test]
fn selection_undo_preserves_utf16_offsets_at_the_utf8_limit() {
    if !isolated() {
        return;
    }
    let prefix = "🙂 זֶה?! ";
    let start = prefix.encode_utf16().count() as isize;
    assert_ne!(prefix.len(), start as usize);
    assert_ne!(prefix.chars().count(), start as usize);
    for extra in [0, 1] {
        let s = Session::new();
        let letters = (MAX_SELECTION_BYTES - '🙂'.len_utf8()) / 'ש'.len_utf8();
        let original = format!("{}🙂", "A".repeat(letters + extra));
        let converted = format!("{}🙂", "ש".repeat(letters + extra));
        *s.engine.injector.text.lock().unwrap() = format!("{prefix}{original} סוף");
        let selection = |text: &str| Selection {
            start,
            length: text.encode_utf16().count() as isize,
            text: text.to_owned(),
        };
        *SELECTION.lock().unwrap() = Some(selection(&original));
        s.tap(Simulated::CTRL_LEFT);
        s.tap(Simulated::CTRL_LEFT);
        if extra == 0 {
            s.pending();
            s.finish();
            assert_eq!(s.text(), format!("{prefix}{converted} סוף"));
            assert_eq!(*SELECTION.lock().unwrap(), Some(selection(&converted)));
            s.tap(Simulated::CTRL_LEFT);
            s.tap(Simulated::CTRL_LEFT);
            s.pending();
            s.finish();
        } else {
            s.idle();
            assert!(s.ready.try_recv().is_err());
        }
        assert_eq!(s.text(), format!("{prefix}{original} סוף"));
        assert_eq!(*SELECTION.lock().unwrap(), Some(selection(&original)));
    }
}

#[test]
fn manual_layout_change_during_preparation_retires_automatic_edits() {
    if !isolated() {
        return;
    }
    for word in ["recieve ", "akuo "] {
        SIMULATED_LAYOUT.store(0, Ordering::SeqCst);
        let s = Session::new();
        let (preparing, resume) = gate(&PREPARE_GATE);
        s.type_text(word);
        reached(&preparing);
        SIMULATED_LAYOUT.store(1, Ordering::SeqCst);
        resume.send(()).unwrap();
        s.idle();
        assert_eq!(s.text(), word);
        assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(Simulated::current_layout(), Some(Language::Hebrew));
        assert!(s.engine.lock().last_action.is_none());
        assert!(s.engine.lock().pending_learning.is_none());
    }
}

#[test]
fn layout_change_during_second_preparation_keeps_the_following_word() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    let (preparing, resume) = gate(&PREPARE_GATE);
    s.type_while_checking("akuo ");
    reached(&preparing);
    // The following letters pin the original layout and force a new plan.
    s.type_while_checking("next");
    let (again, finish) = gate(&PREPARE_GATE);
    resume.send(()).unwrap();
    reached(&again);
    SIMULATED_LAYOUT.store(1, Ordering::SeqCst);
    finish.send(()).unwrap();
    s.idle();
    assert_eq!(s.text(), "akuo next");
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(Simulated::current_layout(), Some(Language::Hebrew));
    assert!(s.engine.lock().last_action.is_none());
    assert!(s.engine.lock().pending_learning.is_none());
}

#[test]
fn late_acknowledgement_cannot_transfer_undo_or_learning() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    let (written, acknowledge) = gate(&INJECT_RETURN_GATE);
    s.type_text("recieve ");
    s.pending();
    s.proceed.send(()).unwrap();
    reached(&written);
    assert_eq!(s.text(), "receive ");
    FOCUS.store(5, Ordering::SeqCst);
    acknowledge.send(()).unwrap();
    s.idle();
    FOCUS.store(1, Ordering::SeqCst);
    assert!(s.engine.lock().last_action.is_none());
    assert!(s.engine.lock().pending_learning.is_none());
    assert!(s.engine.control.history().is_empty());
    s.undo();
    assert!(s.ready.try_recv().is_err());
    assert_eq!(s.text(), "receive ");
}

#[test]
fn declaration_protection_survives_bursts_and_expires_at_the_next_word() {
    if !isolated() {
        return;
    }
    for input in [
        "let recieve ",
        "let mut akuo ",
        "const  keyboad ",
        "fn recieve ",
    ] {
        let s = Session::new();
        s.type_while_checking(input);
        s.checks_ready();
        assert_eq!(s.text(), input);
        s.backspace();
        s.type_text(" ");
        assert_eq!(s.text(), input);
        assert!(s.ready.try_recv().is_err());
        assert!(s.engine.lock().pending_learning.is_none());
        assert_eq!(Simulated::current_layout(), Some(Language::English));
        s.type_text("recieve ");
        s.pending();
        s.finish();
        assert_eq!(s.text(), format!("{input}receive "));
    }
    let s = Session::new();
    s.type_text("let ");
    s.engine.mouse_click();
    s.type_text("akuo ");
    s.pending();
    s.finish();
    assert_eq!(s.text(), "let שלום ");
}

#[test]
fn preparation_never_edits_and_is_retired_by_input_or_focus_loss() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("this ");
    for (i, key) in "comqztxr".chars().enumerate() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_millis(65 * i as u64);
        s.engine.key_event(key, true, time);
        s.engine.injector.text.lock().unwrap().push(key);
        s.engine
            .key_event(key, false, time + Duration::from_millis(20));
    }
    s.checks_ready();
    assert!(s.engine.lock().prepared.is_some());
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), 0);
    s.backspace();
    assert!(s.engine.lock().prepared.is_none());
    s.type_text("r");
    s.engine.mouse_click();
    assert!(s.engine.lock().prepared.is_none());
    assert_eq!(s.text(), "this comqztxr");
    s.type_text("comqztxr ");
    s.pending();
    s.finish();
    assert_eq!(s.text(), "this comqztxrcomputer ");
}

#[test]
fn consecutive_verified_undo_preserves_every_later_character() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    for word in ["recieve, ", "keyboad ", "langauge! "] {
        s.type_text(word);
        s.pending();
        s.finish();
    }
    s.type_text("  xyz");
    assert_eq!(s.text(), "receive, keyboard language!   xyz");
    for expected in [
        "receive, keyboard langauge!   xyz",
        "receive, keyboad langauge!   xyz",
        "recieve, keyboad langauge!   xyz",
    ] {
        assert!(
            matches!(s.engine.lock().last_action, Some(LastAction::Fixed(_))),
            "{expected}"
        );
        s.undo();
        s.pending();
        s.finish();
        assert_eq!(s.text(), expected);
    }
    assert_eq!(s.engine.control.undo_count(), 3);
    assert_eq!(s.engine.control.fixed_count(), 0);
    assert!(s.engine.control.history().iter().all(|edit| edit.undone));
    for word in ["recieve", "keyboad", "langauge"] {
        assert!(crate::complete::suppressed(word));
    }
}

#[test]
fn older_undo_requires_native_ownership_and_exact_suffix() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    for word in ["recieve ", "keyboad "] {
        s.type_text(word);
        s.pending();
        s.finish();
    }
    s.undo();
    s.pending();
    s.finish();
    assert!(matches!(
        s.engine.lock().last_action,
        Some(LastAction::Fixed(_))
    ));
    *s.engine.injector.text.lock().unwrap() = "receive someone ".into();
    s.undo();
    s.pending();
    s.finish();
    assert_eq!(s.text(), "receive someone ");
    assert_eq!(s.engine.control.undo_count(), 1);
    assert!(s.engine.lock().last_action.is_none());
    assert!(!crate::complete::suppressed("recieve"));

    crate::complete::unlist("keyboad");
    let queued = SessionWithPolicy::<false, false>::new();
    for word in ["recieve ", "keyboad "] {
        queued.type_text(word);
        queued.pending();
        queued.finish();
    }
    queued.undo();
    queued.pending();
    queued.finish();
    assert_eq!(queued.text(), "receive keyboad ");
    assert!(!matches!(
        queued.engine.lock().last_action,
        Some(LastAction::Fixed(_))
    ));
}

#[test]
fn undo_history_expires_on_lost_reply_focus_drift_or_suffix_overflow() {
    if !isolated() {
        return;
    }
    for fault in ["lost", "drift", "overflow", "click"] {
        crate::complete::unlist("keyboad");
        let s = Session::new();
        for word in ["recieve ", "keyboad "] {
            s.type_text(word);
            s.pending();
            s.finish();
        }
        if fault == "overflow" {
            s.type_text(&"x".repeat(super::super::word_buffer::MAX_UNDO_SUFFIX - 1));
        }
        s.undo();
        s.pending();
        match fault {
            "lost" => {
                s.engine.injector.lose_ack.store(true, Ordering::SeqCst);
                s.finish();
            }
            "drift" => {
                let (written, ack) = gate(&INJECT_RETURN_GATE);
                s.proceed.send(()).unwrap();
                reached(&written);
                FOCUS.store(5, Ordering::SeqCst);
                ack.send(()).unwrap();
                s.idle();
                FOCUS.store(1, Ordering::SeqCst);
            }
            "click" => {
                s.finish();
                s.engine.mouse_click();
            }
            _ => s.finish(),
        }
        assert!(s.text().starts_with("receive keyboad "));
        assert!(
            !matches!(s.engine.lock().last_action, Some(LastAction::Fixed(_))),
            "{fault}"
        );
        assert!(!crate::complete::suppressed("recieve"));
    }
}

#[test]
fn delayed_explicit_edit_reply_cannot_arm_undo_in_another_field() {
    if !isolated() {
        return;
    }
    for selection in [false, true] {
        let s = Session::new();
        let (written, acknowledge) = gate(&INJECT_RETURN_GATE);
        if selection {
            *s.engine.injector.text.lock().unwrap() = "akuo".into();
            *SELECTION.lock().unwrap() = Some(Selection {
                start: 0,
                length: 4,
                text: "akuo".into(),
            });
            s.tap(Simulated::CTRL_LEFT);
            s.tap(Simulated::CTRL_LEFT);
        } else {
            s.type_text("keyb");
            s.tap(Simulated::SHIFT_RIGHT);
        }
        s.pending();
        s.proceed.send(()).unwrap();
        reached(&written);
        FOCUS.store(5, Ordering::SeqCst);
        acknowledge.send(()).unwrap();
        s.idle();
        FOCUS.store(1, Ordering::SeqCst);
        assert_eq!(s.text(), if selection { "שלום" } else { "keyboard" });
        assert!(
            s.engine.lock().last_action.is_none(),
            "selection={selection}"
        );
        assert!(s.engine.lock().cycle.is_none());
        assert!(s.engine.lock().pending_learning.is_none());
        assert!(s.engine.control.history().is_empty());
        *SELECTION.lock().unwrap() = None;
    }
}
