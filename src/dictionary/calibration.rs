//! Offline, test-only threshold experiments over synthetic labeled text.

use super::*;
use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! {
    static POLICY: Cell<(&'static str, f32)> = const { Cell::new(("baseline", 1.0)) };
}

pub(crate) fn threshold(gate: &str, default: f32) -> f32 {
    POLICY.with(|policy| {
        let (selected, scale) = policy.get();
        default * if selected == gate { scale } else { 1.0 }
    })
}

fn with_policy<T>(gate: &'static str, scale: f32, run: impl FnOnce() -> T) -> T {
    assert!(scale.is_finite() && scale > 0.0);
    struct Restore((&'static str, f32));
    impl Drop for Restore {
        fn drop(&mut self) {
            POLICY.with(|policy| policy.set(self.0));
        }
    }
    let _restore = Restore(POLICY.with(|policy| policy.replace((gate, scale))));
    run()
}

struct Case<'a> {
    line: usize,
    current: Language,
    en: &'a str,
    he: &'a str,
    expected: &'a str,
    sequence: &'a str,
    layout_only: bool,
}

impl Case<'_> {
    fn before(&self) -> &str {
        if self.current == Language::English {
            self.en
        } else {
            self.he
        }
    }
}

fn parse(corpus: &str) -> Result<Vec<Case<'_>>, String> {
    let mut cases = Vec::new();
    for (index, row) in corpus.lines().enumerate() {
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let line = index + 1;
        let fields: Vec<_> = row.split('\t').collect();
        let invalid = || format!("invalid calibration corpus row {line}");
        if !matches!(fields.len(), 4 | 5 | 7) {
            return Err(invalid());
        }
        let current = match fields[0] {
            "en" => Language::English,
            "he" => Language::Hebrew,
            _ => return Err(invalid()),
        };
        if fields[1..4].iter().any(|s| s.is_empty())
            || fields[1].chars().count() != fields[2].chars().count()
        {
            return Err(invalid());
        }
        let layout_only = match fields.get(6).copied().unwrap_or("full") {
            "full" => false,
            "layout-only" => true,
            _ => return Err(invalid()),
        };
        cases.push(Case {
            line,
            current,
            en: fields[1],
            he: fields[2],
            expected: fields[3],
            sequence: fields.get(5).copied().unwrap_or(""),
            layout_only,
        });
    }
    if cases.is_empty() {
        return Err("empty calibration corpus".into());
    }
    Ok(cases)
}

#[derive(Debug, PartialEq)]
struct Observation {
    after: String,
    abstain: Option<&'static str>,
}

fn replay(cases: &[Case<'_>], context: bool) -> Vec<Observation> {
    let mut history = History::default();
    let mut phrase = crate::complete::PhraseContext::default();
    let mut sequence = "";
    let mut previous_mode = false;
    cases
        .iter()
        .map(|case| {
            if case.sequence.is_empty()
                || case.sequence != sequence
                || case.layout_only != previous_mode
            {
                history.clear();
                phrase.clear();
            }
            sequence = case.sequence;
            previous_mode = case.layout_only;
            let keys: Vec<_> = case
                .en
                .chars()
                .zip(case.he.chars())
                .map(|(en, he)| {
                    (
                        en.to_ascii_lowercase(),
                        he,
                        en.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(en),
                    )
                })
                .collect();
            let result = check_and_correct_in_context(
                &keys,
                |k| Some(k.0),
                |k| Some(k.1),
                |k| k.2,
                history.run(),
                en_dict(),
                he_dict(),
                Some(case.current),
                case.layout_only,
                context.then_some(&phrase),
                |_| crate::layout::LayoutSwitch::Switched,
            );
            if let Some(language) = result.lang {
                history.push(language);
            }
            let after = match result.fix {
                None => case.before().to_owned(),
                Some(Fix::Layout { start, text, .. }) => {
                    case.before().chars().take(start).collect::<String>() + &text
                }
                Some(
                    Fix::Spelling { text, .. }
                    | Fix::LayoutSpelling { text, .. }
                    | Fix::Suffix { text, .. },
                ) => text,
            };
            if case.layout_only {
                phrase.clear();
            } else if context {
                for word in after.split(' ') {
                    phrase.observe(word, false);
                }
            }
            Observation {
                after,
                abstain: result.abstain.map(|a| a.tag),
            }
        })
        .collect()
}

#[derive(Default, Debug, PartialEq)]
struct Metrics {
    correct: usize,
    unwanted: usize,
    wrong: usize,
    missed: usize,
    unchanged: usize,
    recovered: usize,
    introduced: usize,
    lost: usize,
}

impl Metrics {
    fn add(&mut self, before: &str, expected: &str, after: &str, baseline: &str) {
        if expected == before {
            if after == before {
                self.unchanged += 1;
            } else {
                self.unwanted += 1;
            }
        } else if after == expected {
            self.correct += 1;
        } else if after == before {
            self.missed += 1;
        } else {
            self.wrong += 1;
        }
        self.recovered +=
            usize::from(expected != before && baseline == before && after == expected);
        let bad = |text: &str| text != before && text != expected;
        self.introduced += usize::from(bad(after) && !bad(baseline));
        self.lost += usize::from(baseline == expected && after != expected);
    }

    fn precision(&self) -> String {
        ratio(self.correct, self.correct + self.unwanted + self.wrong)
    }
    fn recall(&self) -> String {
        ratio(self.correct, self.correct + self.missed + self.wrong)
    }
}

fn ratio(numerator: usize, denominator: usize) -> String {
    if denominator == 0 {
        "n/a".into()
    } else {
        format!("{:.2}", 100.0 * numerator as f64 / denominator as f64)
    }
}

#[test]
#[ignore = "offline report; run make calibrate"]
fn calibration_report() {
    assert!(!Config::global().personal_enabled && !Config::global().rule_stats_enabled);
    println!("# Synthetic corpus sensitivity report; not population accuracy or a tuning recommendation.");
    println!(
        "# One threshold family changes per replay. Scale multiplies its required score lead."
    );
    println!("# Context uses each replay's visible outputs; layout history remains enabled in both modes.");
    println!(
        "# Labels are desired outputs; known-error baselines and updates never replace labels."
    );
    println!("summary\tcorpus\tcontext\tgate\tscale\tlayout\tcorrect\tunwanted\twrong\tmissed\tunchanged\tprecision_pct\trecall_pct\trecovered\tintroduced\tlost");
    for (name, data) in [
        ("moonshot", include_str!("../../tests/data/moonshot.tsv")),
        (
            "development",
            include_str!("../../tests/data/corrections.tsv"),
        ),
        (
            "evaluation",
            include_str!("../../tests/data/evaluation.tsv"),
        ),
    ] {
        let cases = parse(data).unwrap();
        for context in [false, true] {
            let baseline = replay(&cases, context);
            for (gate, scales) in [
                ("baseline", &[1.0][..]),
                ("english", &[0.5, 0.75, 1.25][..]),
                ("hebrew", &[0.5, 0.75, 1.25][..]),
                ("bilingual", &[0.5, 0.75, 1.25][..]),
                ("joint", &[0.5, 0.75, 1.25][..]),
            ] {
                for &scale in scales {
                    let results = with_policy(gate, scale, || replay(&cases, context));
                    if gate == "baseline" {
                        assert_eq!(results, baseline, "replay must be deterministic");
                    }
                    let mut abstentions = BTreeMap::<(&str, &str), usize>::new();
                    for (language, layout) in [
                        (None, "all"),
                        (Some(Language::English), "en"),
                        (Some(Language::Hebrew), "he"),
                    ] {
                        let mut metrics = Metrics::default();
                        for ((case, result), base) in cases.iter().zip(&results).zip(&baseline) {
                            if language.is_some_and(|lang| lang != case.current) {
                                continue;
                            }
                            metrics.add(case.before(), case.expected, &result.after, &base.after);
                            if result.after == case.before() {
                                *abstentions
                                    .entry((layout, result.abstain.unwrap_or("untagged_unchanged")))
                                    .or_default() += 1;
                            }
                        }
                        println!("summary\t{name}\t{context}\t{gate}\t{scale}\t{layout}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", metrics.correct, metrics.unwanted, metrics.wrong, metrics.missed, metrics.unchanged, metrics.precision(), metrics.recall(), metrics.recovered, metrics.introduced, metrics.lost);
                    }
                    for ((layout, reason), count) in abstentions {
                        println!("abstention\t{name}\t{context}\t{gate}\t{scale}\t{layout}\t{reason}\t{count}");
                    }
                    for ((case, result), base) in cases.iter().zip(&results).zip(&baseline) {
                        if result.after != base.after {
                            println!("change\t{name}\t{context}\t{gate}\t{scale}\t{}\t{:?}\t{:?}\t{:?}\t{:?}\t{}", case.line, case.before(), case.expected, base.after, result.after, base.abstain.unwrap_or("untagged"));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn metrics_cover_errors_and_zero_denominators() {
    let mut metrics = Metrics::default();
    assert_eq!(metrics.precision(), "n/a");
    assert_eq!(metrics.recall(), "n/a");
    metrics.add("name", "name", "word", "name");
    metrics.add("typo", "fix", "other", "typo");
    metrics.add("typo", "fix", "typo", "fix");
    metrics.add("typo", "fix", "fix", "typo");
    metrics.add("name", "name", "name", "name");
    assert_eq!(
        metrics,
        Metrics {
            correct: 1,
            unwanted: 1,
            wrong: 1,
            missed: 1,
            unchanged: 1,
            recovered: 1,
            introduced: 2,
            lost: 2
        }
    );
    assert_eq!(metrics.precision(), "33.33");
    assert_eq!(metrics.recall(), "33.33");
}

#[test]
fn corpus_validation_and_labels() {
    for invalid in [
        "",
        "en\tx\tx",
        "xx\tx\tx\tx",
        "en\tx\tשש\tx",
        "en\tx\tש\t",
        "en\tx\tש\tx\t\ts\tinvalid",
    ] {
        assert!(parse(invalid).is_err(), "{invalid:?}");
    }
    let cases = parse("# comment\nhe\tx\tש\tdesired\tknown-error\tseq\tfull\n").unwrap();
    assert_eq!(cases[0].expected, "desired");
    assert_eq!(cases[0].before(), "ש");
    assert_eq!(cases[0].line, 2);
}

#[test]
fn overrides_are_scoped_and_thread_local() {
    assert_eq!(threshold("english", 20.0), 20.0);
    with_policy("english", 0.5, || {
        assert_eq!(threshold("english", 20.0), 10.0);
        assert_eq!(threshold("hebrew", 20.0), 20.0);
        std::thread::spawn(|| assert_eq!(threshold("english", 20.0), 20.0))
            .join()
            .unwrap();
        let panic = std::panic::catch_unwind(|| with_policy("english", 0.75, || panic!("restore")));
        assert!(panic.is_err());
        assert_eq!(threshold("english", 20.0), 10.0);
    });
    assert_eq!(threshold("english", 20.0), 20.0);
}

#[test]
fn joint_sweep_replays_the_actual_acceptance_gate() {
    let decide = || {
        select_plan(
            vec![Proposal {
                plan: Plan::Spell {
                    text: "receive".into(),
                },
                lead: 3.0,
                context_scored: true,
            }],
            Reading::new("recieve", 7),
            Reading::new("רקבןקהק", "רקבןקהק".len()),
            Some(Language::English),
            None,
            &mut String::new(),
            None,
        )
    };
    assert!(decide().plan.is_none());
    assert!(with_policy("joint", 0.75, decide).plan.is_some());
    assert!(with_policy("english", 0.5, decide).plan.is_none());
    assert!(decide().plan.is_none());
}

#[test]
fn replay_preserves_case_layout_mode_and_sequence_boundaries() {
    let corpus = concat!(
        "en\thello\tיקךךם\thello\t\tchat\tfull\n",
        "en\trecieve\tרקבןקהק\treceive\t\tchat\tfull\n",
        "en\tNASA\tמשדש\tNASA\t\tchat\tfull\n",
        "en\trecieve\tרקבןקהק\trecieve\t\tchat\tlayout-only\n",
        "he\takuo\tשלום\tשלום\t\tnew\tfull\n",
    );
    let cases = parse(corpus).unwrap();
    for context in [false, true] {
        let results = replay(&cases, context);
        for (case, result) in cases.iter().zip(&results) {
            assert_eq!(result.after, case.expected, "line {}", case.line);
        }
        assert_eq!(results, replay(&cases, context));
    }
}

/// Replay omissions and adjacent swaps, including plausible alternatives
/// outside the phrase model. Keep real words separate from simulated slips.
#[test]
#[ignore = "offline conversational tuning sweep"]
fn continuation_report() {
    let phrases = [
        (
            "she sent me the",
            "link file message email photo address details",
        ),
        ("upload both", "files documents photos"),
        ("i am sending you the updated", "files links documents"),
        ("he checked his", "mail email inbox calendar"),
        ("she checked her", "mail email inbox calendar"),
        ("checking my", "mail email inbox calendar"),
        ("fill in this", "field form"),
        ("we booked a", "room flight ticket table"),
        ("שלחתי לך", "הודעה תמונה קובץ קישור כתובת מספר"),
        ("שלחו לנו את", "התמונה ההודעה הכתובת הקישור הקבצים הקישורים"),
        ("קבענו", "פגישה שיחה תור"),
        ("שולחת לכם", "הודעות תמונות קישורים קבצים"),
    ];
    let alternatives = [
        ("she sent me the", "dress line bill list flowers money"),
        ("upload both", "lists forms movies albums reports"),
        (
            "we booked a",
            "tour visit cabin train hotel suite car guide",
        ),
        ("he checked his", "watch pulse balance messages"),
        ("fill in this", "blank space survey"),
        ("שלחתי לך", "מכתב שאלה סרטון תשובה"),
        ("קבענו", "מקום מועד תאריך"),
    ];
    let agreement = [
        ("שלחתי לכם", "הודעות קבצים תמונות"),
        ("שולח לך את", "ההודעות ההודעה הקובץ התמונות"),
        ("book both", "tables rooms flights"),
        ("made those", "payments changes decisions"),
        ("check these", "calendars inboxes emails"),
        ("send me an", "address email"),
        ("send me a", "link file message photo"),
        ("send me an updated", "link file message photo"),
    ];
    // Further transport nouns and nearby alternatives. Keep these separate
    // from the original evaluation sets and score clean forms independently.
    let delivery = [
        (
            "send me the",
            "document number picture invitation report attachment",
        ),
        (
            "forwarded those",
            "documents numbers pictures invitations reports attachments",
        ),
        ("please send an", "invitation attachment"),
        ("sharing the", "document picture report"),
        ("שלחתי לה", "מסמך מייל סרטון"),
        ("שלחו לי", "מסמכים מיילים סרטונים"),
        ("תשלח לי את", "המסמך המייל הסרטון המסמכים המיילים הסרטונים"),
    ];
    let nearby = [
        (
            "send me the",
            "doctor member pitcher location resort appointment",
        ),
        (
            "forwarded those",
            "members statements results requests reminders",
        ),
        ("please send an", "invoice announcement"),
        ("שלחתי לה", "מסר מחיר שיר סימן"),
        ("תשלח לי את", "המסר המחיר השיר הסימן המילים"),
    ];
    for (name, group) in [
        ("delivery", delivery.as_slice()),
        ("nearby", nearby.as_slice()),
        ("agreement", agreement.as_slice()),
        ("expected", phrases.as_slice()),
        ("other", alternatives.as_slice()),
    ] {
        for points in [8, 12, 16, 20, 24, 28, 32, 36, 40] {
            with_policy(
                "continuation",
                points as f32 / crate::complete::CONTINUATION_DISCOUNT,
                || {
                    let mut counts = [0usize; 5];
                    for &(context, targets) in group {
                        let (language, dict) = if context.is_ascii() {
                            (Language::English, en_dict())
                        } else {
                            (Language::Hebrew, he_dict())
                        };
                        for target in targets.split_whitespace() {
                            let chars: Vec<_> = target.chars().collect();
                            let mut variants =
                                std::collections::BTreeSet::from([target.to_owned()]);
                            for i in 0..chars.len() {
                                let mut typo = chars.clone();
                                typo.remove(i);
                                variants.insert(typo.into_iter().collect());
                                if i > 0 {
                                    let mut typo = chars.clone();
                                    typo.swap(i - 1, i);
                                    variants.insert(typo.into_iter().collect());
                                }
                            }
                            for typed in variants {
                                if typed != target
                                    && (typed.chars().count() < 4 || dict.contains(&typed))
                                {
                                    continue;
                                }
                                let after =
                                    crate::explain::preview(&typed, language, Some(context))
                                        .unwrap()
                                        .0;
                                let bucket = if typed == target {
                                    3 + usize::from(after != target)
                                } else if after == target {
                                    0
                                } else if after == typed {
                                    1
                                } else {
                                    2
                                };
                                counts[bucket] += 1;
                            }
                        }
                    }
                    println!("{name} discount {points}, correct/missed/wrong/unchanged/unwanted {counts:?}");
                },
            );
        }
    }
}

#[test]
fn moonshot_challenge() {
    let cases = parse(include_str!("../../tests/data/moonshot.tsv")).unwrap();
    let results = replay(&cases, true);
    // These are current errors, kept separately from the frozen desired outputs.
    let errors: Vec<_> = cases
        .iter()
        .zip(&results)
        .filter(|(case, result)| result.after != case.expected)
        .map(|(case, result)| (case.line, result.after.as_str()))
        .collect();
    assert_eq!(cases.len(), 79);
    assert_eq!(
        errors,
        [(69, "חבריים"), (72, "מקוום"), (73, "איחורם"), (79, "מקוום")]
    );
}

#[test]
#[ignore = "offline previews of synthetic names and capitalized typo controls"]
fn moonshot_titles() {
    let panels = include_str!("../../tests/data/moonshot-titles.txt");
    assert_eq!(panels.lines().count(), 4);
    for (rows, (name, count)) in panels.lines().zip([
        ("development", 60),
        ("typos", 34),
        ("independent", 50),
        ("insertions", 200),
    ]) {
        let mut errors = vec![];
        assert_eq!(rows.split_whitespace().count(), count);
        for row in rows.split_whitespace() {
            let (word, expected) = row.split_once('=').unwrap_or((row, row));
            let (actual, _, _) = crate::explain::preview(word, Language::English, None).unwrap();
            if actual != expected {
                errors.push((word, actual));
            }
        }
        eprintln!("{name}: {}/{count} mismatches {errors:?}", errors.len());
    }
}

// Full preview includes context and both layout readings. Keep the desired
// outputs independent of any thresholds or known misses.
fn omega_cases(
) -> impl Iterator<Item = (Language, Option<&'static str>, &'static str, &'static str)> {
    include_str!("../../tests/data/omega-v1.tsv")
        .lines()
        .filter(|row| !row.starts_with('#') && !row.is_empty())
        .map(|row| {
            let fields: Vec<_> = row.split('\t').collect();
            let [layout, context, before, expected] = fields[..] else {
                panic!("bad row {row}")
            };
            let current = match layout {
                "en" => Language::English,
                "he" => Language::Hebrew,
                _ => panic!("bad layout {layout}"),
            };
            (
                current,
                (context != "-").then_some(context),
                before,
                expected,
            )
        })
}

#[test]
fn omega_evaluation() {
    let mut metrics = Metrics::default();
    let mut script_matches = 0;
    let mut total = 0;
    let mut misses = Vec::new();
    for (layout, context, before, expected) in omega_cases() {
        let (after, reason, _) = crate::explain::preview(before, layout, context).unwrap();
        metrics.add(before, expected, &after, before);
        let hebrew = |word: &str| word.chars().any(|ch| ('א'..='ת').contains(&ch));
        script_matches += usize::from(hebrew(&after) == hebrew(expected));
        total += 1;
        if after != expected {
            println!("{before} expected {expected}, got {after} ({reason})");
            misses.push((before, after));
        }
    }
    let bad = metrics.unwanted + metrics.wrong;
    println!("Omega v1 {total} tokens, {metrics:?}, precision {}%, recall {}%, output script {}%, false edits per 10k {:.2}, weighted cost {}",
        metrics.precision(), metrics.recall(), ratio(script_matches, total),
        10000.0 * bad as f64 / total as f64, bad * 10 + metrics.missed);
    assert_eq!(total, 61);
    assert!(misses.is_empty(), "{misses:?}");
}

/// Offline reliability of the leading same-script spelling proposal, before
/// the joint layout and context gates. A lead of four is one acceptance gap.
#[test]
#[ignore = "offline reliability on synthetic labels"]
fn omega_reliability() {
    let observation = |language, word: &str, expected: &str| {
        let assessment = match language {
            Language::English if word.bytes().all(|c| c.is_ascii_alphabetic()) => {
                crate::spell::assess(&word.to_ascii_lowercase(), en_dict(), en_freq(), None)
            }
            Language::Hebrew if word.chars().all(|c| ('א'..='ת').contains(&c)) => {
                crate::spell::hebrew::assess(word, he_dict(), he_freq(), None)
            }
            _ => return None,
        };
        let best = assessment.best?;
        Some((
            (assessment.lead / 4.0) as usize,
            usize::from(best.text.eq_ignore_ascii_case(expected)),
        ))
    };
    let mut fit = [[0usize; 2]; 5];
    let mut held = [[0usize; 2]; 5];
    let reserved: std::collections::HashSet<_> = omega_cases()
        .map(|(_, _, word, _)| word.to_ascii_lowercase())
        .collect();
    for case in parse(include_str!("../../tests/data/corrections.tsv")).unwrap() {
        if case.layout_only || reserved.contains(&case.before().to_ascii_lowercase()) {
            continue;
        }
        if let Some((bucket, hit)) = observation(case.current, case.before(), case.expected) {
            fit[bucket][hit] += 1;
        }
    }
    for (language, context, before, expected) in omega_cases() {
        if context.is_none() {
            if let Some((bucket, hit)) = observation(language, before, expected) {
                held[bucket][hit] += 1;
            }
        }
    }
    let mut error = 0.0;
    let mut count = 0;
    for (bucket, ([wrong, right], [misses, hits])) in fit.into_iter().zip(held).enumerate() {
        // Beta(1,1) prior keeps empty bins neutral and estimates finite.
        let p = (right + 1) as f64 / (right + wrong + 2) as f64;
        error += misses as f64 * p * p + hits as f64 * (1.0 - p).powi(2);
        count += misses + hits;
        println!(
            "lead bucket {bucket}, fit {right}/{}, estimate {p:.3}, held {hits}/{}",
            right + wrong,
            hits + misses
        );
    }
    assert!(count > 0);
    println!("Brier {:.4} over {count} proposals", error / count as f64);
}

/// Replay independent physical readings through the full preview planner.
/// A failed case can be replayed alone with RECAST_TOKEN_SEED.
fn protected_token(seed: usize) {
    // Enumerate the cross product instead of drawing with replacement. Each
    // component is a tempting repair, a layout collision or a technical term.
    const WORDS: [&str; 50] = [
        "akuo",
        "neks",
        "keyboad",
        "recieve",
        "teh",
        "guko",
        "comqztxr",
        "hte",
        "mispell",
        "depoy",
        "moudle",
        "evaluatoin",
        "name",
        "rust",
        "fn",
        "def",
        "let",
        "var",
        "enum",
        "drop",
        "table",
        "where",
        "sql",
        "git",
        "commit",
        "push",
        "force",
        "head",
        "origin",
        "main",
        "switch",
        "backup",
        "diff",
        "http",
        "data",
        "key",
        "email",
        "json",
        "file",
        "false",
        "true",
        "null",
        "default",
        "sababa",
        "shalom",
        "server",
        "path",
        "cache",
        "user",
        "token",
    ];
    let [a, b, c] = [1, 50, 2500].map(|stride| WORDS[(seed / 16 / stride) % WORDS.len()]);
    let token = match seed % 16 {
        0 => format!("https://{a}.{b}/{c}"),
        1 => format!("{a}@{b}.{c}"),
        2 => format!("{a}::{b}({c})"),
        3 => format!("{a}_{b}_{c}"),
        4 => format!("--{a}-{b}={c}"),
        5 => format!("./{a}/{b}.{c}"),
        6 => format!(r#"{{"{a}":"{b}.{c}"}}"#),
        7 => format!("[{a}]({b}/{c})"),
        8 => format!("refs/heads/{a}-{b}-{c}"),
        9 => format!("${{{a}:-{b}/{c}}}"),
        10 => format!("SELECT({a}.{b},{c})"),
        11 => format!("{a}[{b}].{c}"),
        12 => format!("{a}+{b}@{c}.dev"),
        13 => format!("?{a}={b}&{c}"),
        14 => format!("{a}://{b}..{c}"),
        _ => format!("{a}{b}{c}"),
    };
    let context = (seed % 16 == 15).then_some("let mut");
    let (after, reason, _) = crate::explain::preview(&token, Language::English, context).unwrap();
    assert_eq!(after, token, "seed {seed}, {reason}");
}

#[test]
fn structured_token_smoke() {
    for seed in 0..128 {
        protected_token(seed * 15401);
    }
}

#[test]
#[ignore = "two million structured token readings"]
fn omega_structured_tokens() {
    if let Ok(seed) = std::env::var("RECAST_TOKEN_SEED") {
        protected_token(seed.parse().expect("numeric token seed"));
    } else {
        for seed in 0..2_000_000 {
            protected_token(seed);
        }
    }
}
