//! Exercise both direct cycling and passive previews against the simulated editor.
use super::*;

#[test]
fn phrases_cycle_as_one_edit_and_undo_restores_the_exact_source() {
    if !isolated() {
        return;
    }
    for (lang, keys, initial, target) in [
        (0, "good  ", "good  ", "good morning  "),
        (0, "let me ", "let me ", "let me know "),
        (0, "(good!) ", "(good!) ", "(good morning!) "),
        (1, ",usv ", "תודה ", "תודה רבה "),
    ] {
        SIMULATED_LAYOUT.store(lang, Ordering::SeqCst);
        let s = Session::new();
        s.type_text(keys);
        assert_eq!(s.text(), initial);
        let complete = || {
            s.tap(Simulated::SHIFT_RIGHT);
            s.pending();
            s.finish();
        };
        complete();
        assert_eq!(s.text(), target);
        assert_eq!(s.engine.control.fixed_count(), 1);
        assert!(s.engine.lock().keys.is_empty());
        assert_eq!(SIMULATED_LAYOUT.load(Ordering::SeqCst), lang);
        for _ in 0..crate::complete::MAX_CANDIDATES {
            complete();
        }
        assert_eq!(s.text(), initial);
        assert_eq!(s.engine.control.fixed_count(), 0);
        complete();
        assert_ne!(s.text(), initial);
        s.undo();
        s.pending();
        s.finish();
        assert_eq!(s.text(), initial);
        assert_eq!(SIMULATED_LAYOUT.load(Ordering::SeqCst), lang);
    }
}

#[test]
fn phrase_preview_acceptance_and_undo_preserve_the_next_word() {
    if !isolated() {
        return;
    }
    std::env::set_var("RECAST_PREVIEW_TEST", "1");
    for (input, taps, suffix, expected) in [
        ("good ", 1, "team", "good morning team"),
        ("keyb", 2, " ", "keyboard layout "),
        ("let me  ", 1, "now", "let me know  now"),
    ] {
        let s = Session::new();
        s.type_text(input);
        for _ in 0..taps {
            s.tap(Simulated::SHIFT_RIGHT);
        }
        assert_eq!(s.text(), input);
        assert_eq!(s.engine.control.fixed_count(), 0);
        s.type_while_checking(suffix);
        s.pending();
        s.finish();
        assert_eq!(s.text(), expected);
        assert_eq!(s.engine.control.fixed_count(), 1);
        s.undo();
        s.pending();
        s.finish();
        assert_eq!(s.text(), format!("{input}{suffix}"));
    }

    for key in ['\x1b', '\n'] {
        let s = Session::new();
        s.type_text("good ");
        s.tap(Simulated::SHIFT_RIGHT);
        s.tap(key);
        assert!(!s.engine.lock().is_replacing);
        assert!(s.engine.lock().cycle.is_none());
        assert_eq!(s.text(), "good ");
    }
}

#[test]
fn a_phrase_never_replaces_changed_text_or_survives_a_disabled_setting() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("good ");
    s.tap(Simulated::SHIFT_RIGHT);
    s.pending();
    *s.engine.injector.text.lock().unwrap() = "gone ".to_owned();
    s.finish();
    assert_eq!(s.text(), "gone ");
    assert_eq!(s.engine.control.fixed_count(), 0);

    std::env::set_var("RECAST_PREVIEW_TEST", "1");
    let s = Session::new();
    s.type_text("good ");
    s.tap(Simulated::SHIFT_RIGHT);
    assert!(s.engine.lock().cycle.is_some());
    crate::config::Config::update_live(|config| config.phrase_completion = false);
    s.engine
        .control
        .cancel_capture(crate::types::CaptureChange::CorrectionSettings);
    assert!(s.engine.lock().cycle.is_none());
    let s = Session::new();
    s.type_text("good ");
    s.tap(Simulated::SHIFT_RIGHT);
    let st = s.engine.lock();
    let choices = &st.cycle.as_ref().unwrap().candidates;
    assert!(choices.contains(&"goodbye".to_owned()));
    assert!(!choices.iter().any(|choice| choice.contains(' ')));
}

#[test]
fn context_is_local_to_an_uninterrupted_full_mode_field() {
    if !isolated() {
        return;
    }
    std::env::set_var("RECAST_PREVIEW_TEST", "1");
    for interruption in ["none", "cursor", "focus", "enter", "manual", "edit"] {
        FOCUS.store(1, Ordering::SeqCst);
        let s = Session::new();
        if interruption == "manual" {
            *lock_forgiving(&s.engine.control.manual_only_apps) = vec!["editor".into()];
        }
        s.type_text("let ");
        match interruption {
            "cursor" => s.engine.mouse_click(),
            "focus" => FOCUS.store(2, Ordering::SeqCst),
            "enter" => s.type_text("\n"),
            "edit" => {
                s.tap(Simulated::SHIFT_RIGHT);
                s.type_text("m");
                s.pending();
                s.finish();
                assert_eq!(s.text(), "let me know m");
            }
            _ => {}
        }
        s.type_text(if interruption == "edit" { "e " } else { "me " });
        s.tap(Simulated::SHIFT_RIGHT);
        let st = s.engine.lock();
        let cycle = st.cycle.as_ref().unwrap();
        assert_eq!(
            cycle.candidates.iter().any(|s| s == "me know"),
            interruption == "none",
            "{interruption}"
        );
    }
}

#[test]
fn disabling_phrases_ends_direct_cycling_but_keeps_undo() {
    if !isolated() {
        return;
    }
    let s = Session::new();
    s.type_text("please ");
    s.tap(Simulated::SHIFT_RIGHT);
    s.pending();
    s.finish();
    assert_eq!(s.text(), "please let me know ");
    crate::config::Config::update_live(|config| config.phrase_completion = false);
    s.engine
        .control
        .cancel_capture(crate::types::CaptureChange::CorrectionSettings);
    assert!(s.engine.lock().cycle.is_none());
    s.undo();
    s.pending();
    s.finish();
    assert_eq!(s.text(), "please ");
}

#[test]
fn discover_review_and_complete_by_initials_then_undo() {
    if !isolated() {
        return;
    }
    let mut editor = crate::complete::RuleEditor::open(crate::complete::RuleKind::Phrases).unwrap();
    assert!(!editor.act(2).unwrap());
    editor.text = "Weekly Project Update. Weekly Project Update. sentinelquartz.".into();
    assert!(!editor.act(0).unwrap());
    assert!(!editor.act(0).unwrap());
    assert_eq!(editor.text, "Weekly Project Update");
    assert!(editor.act(0).unwrap());
    let s = Session::new();
    s.type_text("wpu");
    for _ in 0..2 {
        s.tap(Simulated::SHIFT_RIGHT);
        s.pending();
        s.finish();
        if s.text() == "Weekly Project Update" {
            break;
        }
    }
    assert_eq!(s.text(), "Weekly Project Update");
    s.undo();
    s.pending();
    s.finish();
    assert_eq!(s.text(), "wpu");
    assert_eq!(SIMULATED_LAYOUT.load(Ordering::SeqCst), 0);
}
