//! One minute of physical events in virtual time. Only the test driver advances
//! the editor. Worker gates control which physical presses precede a reply.
use super::*;

const KEYS: usize = 180 * 5;

struct Minute {
    session: Session,
    expected: String,
    presses: usize,
    seed: u64,
}

impl Minute {
    fn time(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_nanos(self.presses as u64 * 1_000_000_000 / 15)
    }

    fn key(&mut self, key: char, visible: Option<char>) {
        let engine = &self.session.engine;
        engine.key_event(key, true, self.time());
        if let Some(ch) = visible {
            let actual = if Simulated::current_layout() == Some(Language::Hebrew) {
                Simulated::hebrew_char(key).unwrap_or(key)
            } else {
                key
            };
            engine.injector.text.lock().unwrap().push(actual);
            *engine.injector.caret.lock().unwrap().as_mut().unwrap() += actual.len_utf16();
            self.expected.push(ch);
        } else if key == Simulated::BACKSPACE {
            let removed = engine.injector.text.lock().unwrap().pop().unwrap();
            *engine.injector.caret.lock().unwrap().as_mut().unwrap() -= removed.len_utf16();
            self.expected.pop().unwrap();
        }
        engine.key_event(key, false, self.time() + Duration::from_millis(30));
        self.presses += 1;
    }

    fn type_keys(&mut self, text: &str) {
        for ch in text.chars() {
            self.key(ch, Some(ch));
        }
    }

    fn check(&self) {
        let actual = self.session.text();
        assert_eq!(
            actual, self.expected,
            "seed {} press {}",
            self.seed, self.presses
        );
        // The simulated editor appends at the end of its UTF-16 document.
        assert_eq!(
            self.session.engine.injector.caret.lock().unwrap().unwrap(),
            self.expected.encode_utf16().count()
        );
        assert!(self.session.engine.lock().held_keys.is_empty());
    }

    fn edit(&mut self, before: &str, after: &str) {
        self.session.pending();
        self.check();
        self.session.finish();
        self.expected
            .truncate(self.expected.strip_suffix(before).unwrap().len());
        self.expected.push_str(after);
        self.check();
    }

    fn boundary(&mut self) {
        self.session.checks_ready();
        self.check();
        assert!(!self.session.engine.lock().is_replacing);
        assert!(self.session.ready.try_recv().is_err());
    }

    fn document(&mut self, focus: usize) {
        self.session.engine.mouse_click();
        FOCUS.store(focus, Ordering::SeqCst);
        self.check();
        self.session.engine.injector.text.lock().unwrap().clear();
        *self.session.engine.injector.caret.lock().unwrap() = Some(0);
        self.expected.clear();
        assert!(self.session.engine.lock().last_action.is_none());
        assert!(self.session.engine.lock().pending_learning.is_none());
    }
}

fn run(seed: u64) {
    let mut state = seed.wrapping_add(1);
    let mut pick = |limit: usize| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 32) as usize % limit
    };
    FOCUS.store(1, Ordering::SeqCst);
    SIMULATED_LAYOUT.store(0, Ordering::SeqCst);
    crate::complete::unlist("recieve");
    let mut m = Minute {
        session: Session::new(),
        expected: String::new(),
        presses: 0,
        seed,
    };
    *m.session.engine.injector.caret.lock().unwrap() = Some(0);
    m.type_keys("akuo ");
    m.edit("akuo ", "שלום ");
    assert_eq!(Simulated::current_layout(), Some(Language::Hebrew));
    for (key, letter) in "guko ".chars().zip("עולם ".chars()) {
        m.key(key, Some(letter));
    }
    m.boundary();
    // A manual layout chord has no printable Space.
    m.session
        .engine
        .key_event(Simulated::CTRL_LEFT, true, m.time());
    m.presses += 1;
    m.key(' ', None);
    SIMULATED_LAYOUT.store(0, Ordering::SeqCst);
    m.session
        .engine
        .key_event(Simulated::CTRL_LEFT, false, m.time());
    m.type_keys("comqztxr ");
    m.edit("comqztxr ", "computer ");
    m.type_keys(
        "let recieve = translate(\"שלום\", user_id); https://example.org/recieve?x=akuo Zeltvorn ",
    );
    m.boundary();
    m.type_keys("keyb");
    m.key(Simulated::SHIFT_RIGHT, None);
    m.edit("keyb", "keyboard");
    m.type_keys(" ");
    m.boundary();

    // Vary the number of physical presses made during automatic search.
    let suffix = "x".repeat(pick(32));
    let (ready, resume) = gate(&CHECK_GATE);
    m.type_keys("recieve ");
    reached(&ready);
    m.type_keys(&suffix);
    resume.send(()).unwrap();
    m.edit(&format!("recieve {suffix}"), &format!("receive {suffix}"));
    assert!(matches!(
        m.session.engine.lock().last_action,
        Some(LastAction::Fixed(_))
    ));
    for _ in 0..2 {
        m.key(Simulated::CTRL_LEFT, None);
    }
    m.edit(&format!("receive {suffix}"), &format!("recieve {suffix}"));
    assert!(crate::complete::suppressed("recieve"));
    m.type_keys(" recieve ");
    m.boundary();
    assert_eq!(m.session.engine.control.undo_count(), 1);

    m.type_keys("keyboad ");
    m.session.pending();
    m.key(Simulated::BACKSPACE, None);
    m.session.finish();
    m.check();
    m.document(1);

    let (checking, resume) = gate(&CHECK_GATE);
    m.type_keys("keyboad ");
    reached(&checking);
    let (query, reply) = gate(&FOCUS_GATE);
    resume.send(()).unwrap();
    reached(&query);
    m.document(2);
    m.type_keys("other");
    m.document(5); // another field of the original application
    m.type_keys("keyboad");
    reply.send(()).unwrap();
    m.boundary();
    assert!(m.session.engine.lock().pending_learning.is_none());
    // A lost acknowledgement, a manual edit or a late focus change must
    // never grant undo ownership, even with the same visible suffix.
    let fault = pick(4);
    m.type_keys(" ");
    m.session.pending();
    let calls = INJECT_CALLS.load(Ordering::SeqCst);
    match fault {
        0 => {
            m.session
                .engine
                .injector
                .lose_ack
                .store(true, Ordering::SeqCst);
            m.session.finish();
            m.expected = "keyboard ".into();
        }
        1 => {
            m.expected.push('!');
            *m.session.engine.injector.caret.lock().unwrap() = Some(m.expected.len());
            m.session.engine.injector.text.lock().unwrap().push('!');
            m.session.finish();
        }
        2 => {
            let moved = pick(m.expected.len());
            *m.session.engine.injector.caret.lock().unwrap() = Some(moved);
            m.session.finish();
            assert_eq!(
                *m.session.engine.injector.caret.lock().unwrap(),
                Some(moved)
            );
            *m.session.engine.injector.caret.lock().unwrap() = Some(m.expected.len());
        }
        _ => {
            let (written, ack) = gate(&INJECT_RETURN_GATE);
            m.session.proceed.send(()).unwrap();
            reached(&written);
            FOCUS.store(2, Ordering::SeqCst);
            ack.send(()).unwrap();
            m.session.idle();
            m.expected = "keyboard ".into();
        }
    }
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), calls);
    assert!(m.session.engine.lock().last_action.is_none());
    assert!(m.session.engine.lock().pending_learning.is_none());
    m.session
        .engine
        .injector
        .lose_ack
        .store(false, Ordering::SeqCst);
    m.document(1);
    m.type_keys("the the 🙂?! שלום… ");
    let command = "git commit -m \"recieve akuo\"\n";
    let remaining = KEYS - m.presses - command.chars().count();
    // Exercise replay with mixed Unicode and deterministic malformed tokens.
    let tokens = [
        "user_id ",
        "x.rs ",
        "שָׁלוֹם ",
        "👩‍💻 ",
        "a@b.co ",
        "0x1f ",
        "--quiet ",
        "x[] ",
        "foo/bar ",
    ];
    while m.presses + command.chars().count() + 10 <= KEYS {
        m.type_keys(tokens[pick(tokens.len())]);
    }
    m.type_keys(&" ".repeat(KEYS - m.presses - command.chars().count()));
    assert!(remaining > 500);
    m.boundary();
    m.document(2);
    *lock_forgiving(&m.session.engine.control.manual_only_apps) = vec!["secret.exe".into()];
    let calls = INJECT_CALLS.load(Ordering::SeqCst);
    m.type_keys(command);
    m.boundary();
    assert_eq!(m.expected, command);
    assert_eq!(INJECT_CALLS.load(Ordering::SeqCst), calls);
    assert_eq!(m.presses, KEYS);
    assert_eq!(m.time(), SystemTime::UNIX_EPOCH + Duration::from_secs(60));
    assert_eq!(Simulated::current_layout(), Some(Language::English));
    assert_eq!(Simulated::focus(), Some(2));
    assert!(m.session.engine.lock().last_action.is_none());
    assert!(m.session.engine.lock().pending_learning.is_none());
}

#[test]
fn impossible_minute_smoke() {
    if isolated() {
        for seed in 0..4 {
            run(seed);
        }
    }
}

#[test]
#[ignore = "The Impossible Minute: seeded shared engine stress test"]
fn benchmark_impossible_minute() {
    if !isolated() {
        return;
    }
    if let Ok(seed) = std::env::var("RECAST_MINUTE_SEED") {
        run(seed.parse().expect("numeric minute seed"));
    } else {
        for seed in 0..2048 {
            eprintln!("minute seed {seed}");
            run(seed);
        }
    }
}
