# Native UI smoke test

Run these checks on macOS and Windows. Cross-target Clippy verifies compilation;
it does not verify native drawing, privacy grants, focus, or display scaling.

1. Launch from Finder/Explorer and a terminal. Confirm the menu has Status, current-app mode, quick app pause, Pause,
   Recent corrections, Language preference, Settings, Help, and Quit. On macOS, the icon should remain
   compact in light and dark appearances, with no terminal banner in its title.
2. Pause, resume, and disable correction. Check distinct icon shapes, matching
   status text, and the pause countdown. Re-enable correction after this check.
3. Use the visible navigation to open each Settings section. Change spelling, sensitivity, and shortcuts; verify
   immediate behavior and persistence after restarting. A conflicting shortcut or
   environment override should show an explanation and restore the previous value.
   Select Balanced, Prefer English, and Prefer Hebrew in both the menu and General;
   check matching selection, persistence, and rollback when RECAST_PREFER is set.
4. Choose an application and change its mode. Switch applications, choose Use last
   application, and confirm the identifier before changing its mode. Restore the
   original mode afterward. Open and cancel each existing word-rule editor.
5. Open practice from Help. Verify one exercise step at a time, actual correction,
   undo, completion, Done, and Start over. Start over must focus the enabled field.
   On Windows, missing keyboards should show a Settings link and update on return.
   On a fresh Mac account, check the staged Accessibility and keyboard setup.
6. Generate several corrections, including Hebrew, and open history. Verify original
   and replacement columns, timestamps, Details, and Ignore. New corrections must
   not shift the displayed snapshot. Refresh and paginate through the history.
7. On Windows, check 100%, 125%, 150%, and 200% display scaling. Move each window
   between monitors with different scales, resize it to its minimum, and check
   readable fonts, unclipped controls, and reachable history pagination. Include
   the log window and modal word-rule editors.
8. Resize Settings and practice to minimum height. Scroll to every control without
   shrinking text or hit targets. Tab to offscreen controls and confirm they become
   visible. Switch sections after scrolling; verify navigation remains reachable.
   Choose English `recieve` and Hebrew `תודדה`. Verify that the preview keyboard
   follows the example. Override it, then change sensitivity and confirm the
   result updates without another click. Switch sections and back. The selected
   example and keyboard should persist. Cycle examples rapidly and verify that
   only the last result remains visible.
   Enable spelling and **Fix merged words**. Preview `howareyou` on Conservative
   and check that the result explains the edit limit. Change to Balanced and
   verify `how are you`. Try `תודהרבה` and `akuoguko`, then turn off **Fix merged
   words**. Check that the selected example stays unchanged and the preview
   explains why. Restore the original settings.
   Turn on completion and **Suggest common phrases**. Choose the `good` and
   `תודה` completion examples. Check the keyboard follows each example and the
   first choices are `good morning` and `תודה רבה`. Turn phrases off and check
   that word choices remain. Disable completion and check that the phrase
   control becomes unavailable without losing its value. Restore both settings.
   Preview must not type, switch the OS layout, learn, or increment correction counts.
   Change sensitivity and preview again. Verify selection and results remain stable
   across tray refreshes. Check original/replacement alignment separately with
   `(שלום!)`, `(hello!)`, digits, and mixed text; timestamps must remain separate.
9. In practice, select an undo-only key. Verify unchanged/ignored words remain
   unchanged, exceptions survive, and corrected words restore. Existing shortcuts
   must survive unless explicitly edited. Shared keys retain the double-tap delay.
10. Navigate with Tab, Shift+Tab, Space, and arrow keys. Check VoiceOver/Narrator
   labels. Minimize and reopen each window from the tray. Closing a secondary
   window must leave correction running; closing the log must stop logging.
11. On Windows, rapidly scroll Settings past partially clipped controls, tab to
    offscreen fields, switch sections after scrolling, and resize repeatedly.
    Cover and uncover the window. Vacated control areas must repaint with the
    system form background; no stale text trails or duplicated controls remain.

The Windows GDI regression test checks background erasure and movement of clipped
and fully offscreen controls without taking focus:

```powershell
cargo test native_form_erases_stale_pixels_and_moves_offscreen_controls
```

## Upgrade and startup acceptance

On each platform, start with v0.8.0 and disposable settings. Save a nondefault
shortcut, an ignored word, and an abbreviation. Quit, replace the installed
copy with the release candidate, and confirm those settings still work.
Enable start at login, sign out and back in, and confirm one running listener.
Disable start at login and confirm it stays off at the next login.

On Linux and macOS, run `--status` from the portable download while the installed
copy is running. Verify that it reports the installed process. On Linux,
disconnect the last keyboard while leaving a mouse connected. Status should
show keyboard capture unavailable and recover after reconnecting a keyboard.
Start Linux ReCast separately with `--window` and `--gui`. From another terminal,
run `recast --stop` and verify the interface closes and the listener exits.
Check that the dashboard restores normal terminal input and display.
With ReCast already running on Linux or Windows, run `recast --gui` with output
redirected to a file. Verify that it reports the terminal requirement and that
the original listener keeps running.
On Linux, repeat startup with a test environment that allows opening
`/dev/uinput` but refuses virtual device creation. Check the default launch,
`--foreground`, `--gui`, and `--window` separately. Each must report the
device error, exit with code 1, and leave the existing listener running.

## Editing and replay acceptance

Use disposable documents and default US/Hebrew layouts. Record the commit/build,
OS, compositor, application/version, mode, layouts, and result for each trial.
Run every scenario in Full and Manual only modes; in Manual only, automatic edits
must never occur. Explicit conversion/completion/undo must remain available.

Open `tests/native-editing.html` locally for a browser fixture with a textarea,
rich-text chat, a second focus target, password and read-only probes. It provides
ten scenarios and exports bounded event traces locally. The two round-trip
checks require intermediate text observations in the original field. The
consecutive undo check also requires a collapsed caret after the suffix. If
native edits produce no observable intermediate events, record the run as
unverified. Use a fresh session for the undo check to avoid prior suppression.
Type physically.
JavaScript keyboard events do not exercise OS capture, and Windows ignores
foreign injected keyboard events. An unchanged selection counts as unsupported,
not a passing conversion test. Exported traces contain fixture text; use sample
text only. Test native applications as well:

| Platform | Everyday typing | Coding / terminals | Chat / mixed text |
| --- | --- | --- | --- |
| macOS | TextEdit plain and rich documents | VS Code, Terminal | Safari/Chrome fixture and a disposable chat draft |
| Windows | Notepad/native Edit, WordPad or another RichEdit host | VS Code, Windows Terminal | Edge/Chrome fixture and a disposable chat draft |
| Linux X11 | GTK text editor | VS Code, terminal | Firefox/Chromium fixture |
| GNOME Wayland | GTK editor with AT-SPI helper and Shell extension | terminal, VS Code | browser fixture; record accessibility support |
| KDE Wayland | Kate/Qt editor with AT-SPI bridge/helper | Konsole, VS Code | browser fixture; record accessibility support |

For each supported combination:

1. Type `recieve` followed by Space, three rapid Spaces, and rapidly Space/Enter.
   The result must contain intact corrected or untouched words, every intended
   space, and exactly one Enter. Repeat 20 times, including typing the next word
   before correction finishes. Record corruption separately from abstention.
2. Type a typo and immediately click another field or switch applications. The
   destination field must remain unchanged. Repeat with cursor navigation,
   select-all/delete, native undo, and a layout switch during pending correction.
3. Try `const recieve = "שלום";`, `API_URL`, a URL, Hebrew with niqqud, emoji,
   and intentional slang. Manual only must preserve exact text until a gesture.
4. Select `akuo` within `left akuo שלום🙂 right`. Double-Ctrl must change only
   the selection to `שלום`; repeat to restore exact original text. Change the
   selection or focus before completion. Try moving to another four-character
   selection in the same field during the read, then again during the write.
   ReCast must leave the new selection intact and never replace its text. Test
   readonly/password controls, an empty selection, and a selection over 64 KiB:
   all must be declined. The clipboard must remain unchanged.
   Enable Smart selection rescue in Settings > Shortcuts. Select
   `See akuo guko! שלום יקךךם` between emoji. Double-Ctrl should leave
   `See שלום עולם! שלום hello` selected. Repeat to restore the original.
   Check that the layout, clipboard and correction count stay unchanged.
   Try a clean bilingual sentence and check that no edit or undo entry appears.
   Disable the option and verify the original whole-selection behavior.
5. Test Dvorak, Colemak, a dead-key layout, standard US and Hebrew. macOS/Linux
   must pause on incompatible mappings and resume on supported layouts. Linux
   custom mappings using unchanged standard names are outside name validation.
6. Disable/re-enable the helper or GNOME extension, switch windows, and test
   lock/unlock. Missing required layout/focus information must decline edits.
7. On macOS, bind completion to Left Shift, type `ther`, and cycle through at
   least 24 offers, including original-text checkpoints. Repeat with quick taps
   and deliberate taps. The source must stay `ther` while a small strip changes its highlighted offer.
   Verify the filled highlight remains legible in light and dark appearance,
   including the original-text choice. Check long English
   and Hebrew choices, and a caret near each screen edge (including a secondary
   display): the strip must stay on screen and open above a low caret.
   Space accepts exactly once; no leftover first letters such as `wtthrough`.
   Repeat in Spotlight with its inline autocomplete visible; earlier query text
   must survive acceptance, and Enter must cancel without a duplicate launch. Include a word before the prefix
   and trailing spaces; undo must restore `ther` and preserve surrounding text.
8. On Windows, Linux, and macOS, request spelling and completion while typing
   quickly. Rapid taps must continue cycling without freezing input. During a
   slow lookup, type another letter, add spaces, navigate, click another field,
   or change the shortcut: no stale replacement may appear. Repeat with app
   rules enabled. In Recent corrections, verify the original/replacement are
   identifiable and Ignore word explains that it affects future corrections.
9. In Recent corrections, ignore a capitalized word, then choose Allow again.
   The button and protection status must update immediately; unrelated word
   rules must survive. Check a failed save shows an error and leaves protection
   unchanged. With only single-tap undo enabled, history and practice must name
   that key; shared undo/action keys must mention the 500 ms delay.

An optional Windows native integration test opens its own disposable Edit control,
takes focus, checks cancellation, replacement, stale selection, exact undo, and
read-only rejection. Run in a logged-in Windows desktop and keep it foreground:

```powershell
cargo test native_selection_round_trip -- --ignored --nocapture
```

The layout regression test opens a host that ignores layout requests and an
embedded Edit control that accepts them. With English and Hebrew installed, it
checks that layout reads and switches follow the focused control. Keep its window
foreground until it closes:

```powershell
cargo test layout_switch_reaches_focused_control_instead_of_host -- --ignored --nocapture
```

The Linux/Hyprland replay runner exercises real capture and replacement delivery:

```sh
python3 scripts/check_linux_replay.py --binary /path/to/candidate/recast \
  --restore /path/to/installed/recast --output /tmp/recast-replay.json --rounds 20
```

It replaces a standalone daemon for the trial and restores the specified installed
binary afterward. Read its help and use a disposable desktop session. It is not a
GNOME/KDE harness. macOS Carbon main-thread/worker access is checked separately by
`cargo test --test macos_layout`; that test does not prove editing correctness.

Linux Hyprland/GTK trials are recorded in `CORRECTION-UX.md` and `PERFORMANCE.md`.
Other native desktops and Windows still require runtime checks. Cross-target
compilation, engine simulations, and fixture checks must not be reported as
native acceptance or measured end-to-end typing latency.

### Phrase completion

Use default settings with no custom rules for these examples.

1. Type `Good`, press Space twice, then tap Right Shift. Check the first
   choice reads `Good morning`. On macOS, ensure the document still reads
   `Good` followed by two spaces. Type `team` to accept. On every platform
   the two spaces should now separate `morning` and `team`. In a verified
   editor, undo and check that both spaces and `team` survive.
2. In Hebrew, type `תודה` and Space. Request completion. Look for `תודה רבה`
   and `תודה מראש` on the first page. Cycle to the original, check the
   layout stays Hebrew, then continue to the next page.
3. In Full mode, type `let me` and Space. The first choice should complete
   `let me know`. Repeat after clicking into a different field between
   `let` and `me`. The second field must not inherit the continuation.
4. Type `keyb` without Space. Check the first two choices are `keyboard`
   and `keyboard layout`. Choose the phrase, press Space and undo. The
   original prefix and one space should remain. In macOS previews also try
   Escape and Enter before acceptance. Neither should insert a phrase.

### Two-field focus changes on Hyprland

Use a disposable desktop account. This test stops a standalone daemon and
generates real keyboard input through uinput. Close unrelated windows, keep the
test window in front and leave the physical keyboard alone. Pass `--restore`
with the previous binary if it should restart after the trial.

```sh
python3 scripts/check_linux_replay.py --binary /path/to/candidate/recast \
  --restore /path/to/installed/recast --output /tmp/recast-focus-helper-0.json \
  --rounds 8 --spaces 1 --space-hold-ms 125 --focus-delay-ms 0 --helper 1
```

Repeat at 1, 5, 25 and 125 ms with separate output files. Repeat the series
with `--helper 0`, then with `--helper 0 --wayland 0`. Confirm the actual
delivery path in the logs. The requested delay starts when GTK sees the space.
Compare it with `focus_moved_ms`, measured from the triggering key press.

Each cold start first requires a successful correction without moving focus.
The second field then contains the same `recieve ` ending as the first.
During the race, `passed` allows either a complete correction before the move
or an unchanged word. Count `corrected` and `unchanged` separately. Check
both buffers, both carets and the layout. Even a transient write to the second
field or a late edit to the first fails the trial. Retain the JSON on failure.

## Fluid correction regression checks

- While a correction is pending, type a short sentence ending in `keyb ` so the
  following text exceeds 32 characters. Completion and spelling alternatives must
  still act on the latest word; double Ctrl converts that word when the older
  undo has expired. Undo-only must remain a no-op. Repeat at exactly 32 and 33
  following characters, with extra spaces and Hebrew. New typing, navigation,
  Enter, secure input, exclusions, and a focus change must not revive an old word.
- Type `recieve Next` continuously, capitalizing with each Shift key in separate
  trials. The first word's correction must not require waiting for Shift release,
  and undo must preserve `Next` exactly. Repeat with an initially capitalized
  `Recieve `. A bare configured Shift tap must still request suggestions and
  prevent an older automatic result from changing the preview. Ctrl+Shift,
  navigation, and real layout changes must continue canceling stale work.
- While a correction is landing, finish another word with one or three spaces.
  Request spelling or completion immediately afterward, then try Backspace into
  that word. Both actions must use the latest word and preserve the earlier
  corrected text. Separately, undo the earlier correction: later text must survive.
  Repeat in English and Hebrew, and with Space accepting a completion while its
  replacement is pending. Navigation, unknown fragments, and layout restoration
  must not revive older or incomplete word tracking.
- Type a mixed-language draft continuously, including `recieve next` and several
  extra spaces after a typo. Do not pause to let correction finish. In supported
  native fields, a delayed same-layout spelling fix must preserve the following
  text and remain undoable. Check Hebrew spelling too. Repeat in unsupported
  fields: a missed fix is acceptable; blind deletion of later text is not.
  Enter, navigation, focus changes, and layout changes during lookup must cancel
  stale edits. Record correction misses separately from corruption and latency.
- After `recieve ` becomes `receive `, type `next`, request undo, and keep typing
  without waiting. Supported native fields should preserve the added text while
  restoring `recieve`. Repeat with a Space before the undo gesture and a Space
  typed while undo is pending; the next typo should correct without a warmup.
  Repeat after a layout correction, including text typed before layout restoration:
  its characters must survive verbatim. Text that cannot be verified, Enter,
  focus changes, and navigation must prevent a stale edit.
- In TextEdit plain and rich text, correct a word in the middle of a document.
  Check that surrounding formatting, text, and caret survive native replacement.
  Repeat in a control without writable Accessibility text ranges; keyboard fallback
  must preserve the same text. Check host Undo as well as ReCast undo.
- After `recieve ` becomes `receive `, type `next` then use ReCast undo.
  Supported macOS fields and Windows native Edit/RichEdit controls must contain
  `recieve next`. Repeat with Backspace, 32/33 suffix characters, multiple spaces,
  Hebrew, and input arriving during replacement. Unsupported controls must decline
  extended undo without deleting anything; spaces-only undo remains available.
- Change text externally, move the caret, or switch focus before extended undo.
  Stale text must never be rewritten. Verify separate single-Ctrl undo acts without
  the shared-key 500 ms wait, and Settings explains shared bindings.


### Linux continuous typing and injector layout

The disposable GTK harness requires a foreground Hyprland session, PyGObject,
GTK 3, libevdev, and input/uinput access. It takes focus temporarily, injects
only into its own field, and restores the prior layout/window. Stop any supervised
instance first; use `--restore /absolute/path/to/recast` only if a standalone
instance should be restarted afterward. The helper-enabled trial enables the GTK
accessibility bridge in its own process, even if the invoking shell disables it.

```sh
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-suffix.json --rounds 6 --queued --suffix next --spaces 1
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-undo.json --rounds 1 --queued --suffix next --spaces 1 --undo-expected 'recieve next'
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-injector.json --rounds 6 --queued --helper 0 --wayland 0 --injector-layout 1 --expected-layout 0
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-layout.json --rounds 6 --queued --helper 0 --word akuo --expected שלום --spaces 1 --expected-layout 1
python3 scripts/check_linux_replay.py --binary target/release/recast --output /tmp/recast-speed.json --rounds 8 --helper 0 --spaces 1 --space-hold-ms 125 --max-latency-ms 100
```

`--helper 0 --wayland 0` explicitly tests kernel replay. `--helper 0` alone
allows compositor input. `replacement_ms` measures the first trigger Space press
to the expected GTK text-buffer change, not display paint. Latency checks are
opt-in; queued trials and following text measure different workloads. Set
`GDK_BACKEND=x11` to exercise GTK through XWayland in the same Wayland session.
`--caps` requires an actual Caps Lock binding and rejects remapped keys.

Undo deliberately suppresses a rejected word for the session, so undo trials use
one round. Run separate trials for actual native GNOME/KDE Wayland, Sway and X11,
and for native macOS/Windows apps; cross-compilation cannot validate their UI.

## Keyboard review matrix

Run every row against the same basic journey. Use a disposable profile and
synthetic text. Record the first point where the writer would have to stop,
open another window, or repair text by hand.

1. Open Help and Practice. Compare the advertised keys with the current
   bindings. Complete the three steps in one field, without clearing it.
   Confirm no new history, learning or first-correction notice. Check the
   recovery action and Start over when a step is unavailable.
2. In a supported editor, try a correction, a protected word, a saved
   abbreviation, a completion, an explicit spelling request and a selected
   layout conversion. Repeat in the other language. Try `thbyrbhy` on English
   with Left Shift and normal defaults. Check **אינטרנט**, local alternatives,
   the original, two trailing spaces and undo. Test application rules separately.
3. Browse quickly. On Mac, press Space during a delayed highlight change.
   Verify the displayed choice wins and Space occurs once. Cancel with Escape,
   focus loss and Enter. Check the original text on every page. Test narrow
   screens, long shared prefixes, increased contrast and reduced motion.
   At 360 points wide, mix short Hebrew words with long alternatives.
   Short choices should remain readable and the original action recognizable.
4. Tab through all Settings pages, rapidly change examples and check that
   only the final result remains. Confirm a screen reader announces stable
   field names as results change. Verify key swaps survive a relaunch and
   conflicting environment overrides leave bindings unchanged.
5. Undo a fix, inspect History, and resume just that word. Repeat with a
   separately saved exception and confirm the saved rule remains. Check
   incoming corrections, Refresh, resizing and pagination. Stop logging from
   inside the log window. Confirm entries remain available until a new log
   starts or the window closes. Verify the tray follows the recording state.
6. Check the Linux window and terminal dashboard where available. Try 40×12,
   80×24 and 124×36 terminals. Visit all three tabs, scroll help, select a
   paused word, resume it with **u**, and confirm Quit stays discoverable.

| Pass | Configuration | Extra check |
| --- | --- | --- |
| 1 | Defaults | Run the entire line without moving the caret. |
| 2 | Prefer Hebrew, minimum window | Check RTL alignment and reachable footer buttons. |
| 3 | Right Ctrl undo, Left Ctrl double tap | Undo immediately. Double-tap conversion still works. |
| 4 | Left Ctrl shared with Either Ctrl | Explain the delay and offer to keep undo on the chosen side. |
| 5 | Swapped Shift keys, wide window | Help, Practice and actual gestures agree. |
| 6 | Automatic spelling and completion off | Explicit spelling stays available. Ask before enabling completion. |
| 7 | Double tap and completion key disabled | Guide setup before accepting input for a blocked step. |
| 8 | Prefer English, 14-character completion minimum | Offer a usable longer prefix. |
| 9 | Timed pause or missing focus support | Offer recovery without making a silent edit. |
| 10 | Manual-only application | Keep automatic checks off in that editor. Explicit suggestions still work. |

For automated coverage, run `make test`, the Python desktop and replay tests,
`node scripts/test_gnome_extension.cjs` and `node scripts/test_native_editing.cjs`.
Run `RECAST_MINUTE_SEED=2901 make impossible-minute` through seed 2910 for ten
additional typing schedules. Omit the variable for the full 2,048-seed sweep.
These checks exercise the engine, CLI and fixtures. Live keyboard permissions,
screen readers and host editors still require native checks.

## Personal phrase discovery

1. In a test profile, open **Settings > Word rules > Personal phrases**.
   Type `draft greeting` without saving. Choose **Find phrases…**, type a
   unique sentence and choose **Analyze**. Check that the empty result keeps
   the text editable. **Back to list** should restore the unsaved greeting.
2. Choose **Find phrases…** again. Paste the sample below and analyze it.

   ```text
   Weekly Project Update. Private singleton.
   Weekly Project Update.
   יום הולדת נפלא
   יום הולדת נפלא
   ```

3. Check for two suggestions with counts and initials. Delete one suggestion,
   choose **Add to list** and check that only the retained phrase and the
   original greeting appear. Undo in the editor must never reveal the sample.
   Cancel. Reopen and confirm the original file has not changed.
4. Repeat and save both suggestions. Check the file contains no count lines
   or singleton. Type `wpu` and, separately, `יהנ` in their respective layouts.
   Request completion before Space, cycle to the saved phrase, accept and undo.
   Confirm exact initials and original layout return. Disable phrase
   suggestions and verify neither saved phrase is offered.

## Draft review

1. Use default settings and a clean profile. Open **Review draft…** in the tray
   or Linux control window. Type `akuo ` into the draft and verify the original
   stays intact. Switch to a regular editor and confirm correction resumes.
   Return, clear the field and choose **Try example**.
2. Expect six unchecked changes on two pages. Check that `lnik` becomes
   `link`, `recieve` becomes `receive`, `akuo guko` becomes `שלום עולם`,
   `קישיר` becomes `קישור` and `goodmorning` becomes `good morning`.
   Select only spelling. Confirm all three spelling changes across both
   pages and no other changes. Clear spelling and select layout.
3. On the second page, use **Locate** on the spacing change. Check the
   highlighted word, then check the change and locate the full replacement.
   Repeat with an emoji and blank lines at the start of the original.
   Choose **Select all**, **Select none**, then copy the result by hand.
   Verify punctuation, spacing, line breaks and the current layout.
4. Resize to minimum dimensions. Navigate with Tab, including **Locate** and
   the result field. Check that long suggestions remain inspectable in the
   result. Choose **Edit original** and verify the original input returns.
5. Review a long passage, cancel, then review a different draft. The previous
   result must never replace the new review. Close while a review is running.
   Reopen and verify the input is empty and live correction still works.
