# Correction experience review

This review follows automatic layout and spelling correction, explicit spelling
and completion, conversion, selected-text rescue, undo, ordinary editing, startup,
and feedback. It evaluates code paths and simulated interactions, not a live
usability study. The intended experience is to keep writing in an ordinary app
without preparing an example or waiting for correction.

## Design decisions for everyday typing

The test for each change is whether a writer can keep their place in a sentence.
These examples influenced the design. The tradeoffs below are specific to ReCast.

- **Teach one action at a time.** [Apple’s onboarding guidance](https://developer.apple.com/design/human-interface-guidelines/onboarding)
  recommends optional, interactive learning. Practice uses a single real field.
  Correcting `akuo`, undoing it and completing `keyb` use the same caret. Each
  instruction changes only after the engine confirms the operation. A restart
  is always available. A paused listener or missing keyboard gets a recovery
  action in the same window.
- **Accept what the writer can see.** [Mac typing suggestions](https://support.apple.com/guide/mac-help/mchlp2299/mac)
  use Space for acceptance. [Microsoft SwiftKey](https://support.microsoft.com/en-us/swiftkey-keyboard/how-does-the-spacebar-work-with-autocorrect-in-microsoft-swiftkey-keyboard)
  illustrates how much the meaning of Space depends on a keyboard’s settings.
  In ReCast, Space normally finishes a word. On macOS, the writer explicitly
  requests a preview first. A subsequent key accepts the last visible choice,
  even if another tap is still processing. Enter still belongs to the host app.
  Windows and Linux show a choice by replacing the word directly.
- **Make a mistake cheap to reverse.** [Google’s Gboard help](https://support.google.com/gboard/answer/7068415?hl=en)
  puts undo within one keypress. [Nielsen Norman Group’s usability heuristics](https://www.nngroup.com/articles/ten-usability-heuristics/)
  emphasize user control and recovery. ReCast keeps Backspace available for
  ordinary edits and offers a dedicated Ctrl. Undo can also pause that word.
  A separate Resume word action ends just that pause, leaving saved rules alone.
- **Keep shortcuts discoverable.** [Raycast’s Action Panel](https://manual.raycast.com/action-panel)
  and [Microsoft’s shortcut guidance](https://learn.microsoft.com/en-us/windows/apps/develop/input/keyboard-accelerators)
  show gestures alongside their actions. Practice, help and the dashboard use
  the actual bindings. Settings shows both sides of a proposed Ctrl split.
  Swapping suggestion keys saves both together. The compact caret strip stays
  focused on the choices.
- **Explain a block where it happens.** [IBM Carbon](https://carbondesignsystem.com/patterns/notification-pattern/)
  recommends timely, relevant feedback. [GOV.UK’s error guidance](https://design-system.service.gov.uk/components/error-message/)
  pairs the problem with a way to fix it. The first correction hint contains
  only gestures. Settings explains conflicts and keeps the last working keys.
  History shows the captured reason and the effect of an exception in place.
- **Keep the active control visible.** [W3C’s focus guidance](https://www.w3.org/WAI/WCAG22/Understanding/focus-visible.html)
  informed the keyboard checks. Native forms preserve the focused control
  across a rebuild when it remains available. A suggestion highlight is a
  separate visual cue and never takes focus from the host field. The macOS
  outline and static feedback options respect system display preferences.

### A bilingual case that changed the ranking

For `thbyrbhy` on the English keyboard, a spelling request offered “thorny”
while a word boundary recovered **אינטרנט**. The spelling gesture now asks the
same layout checker for a whole-word repair when the visible reading is weak.
A confident repair comes first. Local alternatives remain available, and a
strong visible reading keeps priority. The lookup cannot change the layout.
Only committing the choice can do that. This leaves automatic thresholds intact.

[The keyboard review checklist](tests/native-ui.md#keyboard-review-matrix)
covers configuration, platform differences and live checks.

## What should move during a correction

A correction should leave you ready to type the next letter. The editor can
verify the entire word and the text that follows it even when only two letters
need changing. The same principle applies to spelling, layout conversion,
completion and undo. The original text remains available for undo.

- In macOS fields with writable ranges, correcting `recieve Next` can change
  only `ie` to `ei` and return the caret to the end of `Next`. Range-only
  fields can also fix `keyboad Next` by inserting just `r`. A native undo can
  delete the `r` alone, leaving the following letter and its formatting intact.
  Keyboard-driven editors need a nonempty replacement. Where possible, ReCast
  reuses a letter inside the word so Space or smart punctuation stays put.
  ReCast edits through the caret when the tail is too short to distinguish
  the old and new caret positions or only Shift and arrows can select text.
- During an ordinary same-layout macOS correction, typing continues while
  ReCast waits for the word and Space to appear and prepares the replacement
  and expected text. The event tap starts holding keys only if the prepared
  edit matches the text already delivered. A plain Backspace can shorten
  the newly buffered word during an automatic fix. ReCast discards the old
  offsets, checks the updated text and verifies focus and caret again. A
  deletion that reaches the separator cancels the pending edit. Backspace
  queued during delivery follows ordinary editing rules on release.
- Layout changes and explicit preview acceptance hold keys earlier. All
  Mac editors receive the accepting key after the choice lands or the edit
  is refused. Within a preview page only the highlight and text colors
  change. Choosing the original preserves the current text.
- When the editor supports it, a single accessibility reply confirms the
  selected range, selected text and full document before the write. ReCast
  waits for delayed input inside the edit. A change to the surrounding
  document ends the wait and leaves the host's caret alone.
- When a correction must end at the caret, keeping the matching prefix still
  helps. Completing `keyb` to `keyboard` can insert just `oard`. Windows
  Unicode Edit and RichEdit controls and keyboard replay on Windows and Linux
  also keep the prefix. For `recieve ` this cuts keyboard replay from eight
  Backspaces and eight typed characters to five of each, including Space.
- Windows prepares the expected result before selecting text. For single-line
  Unicode fields, it reads enough to detect an unexpected extra character,
  then checks the reported length. Multiline text and ANSI controls keep
  the general readback path.
- Linux AT-SPI leaves matching letters, spaces and later words in place.
  Correcting `keyboad` inserts only `r`. Undo deletes only that letter.
  For `recieve` it inserts one `e`, verifies the entire captured span, then
  removes the old `e`. A focus change between those calls can leave the
  extra letter. The helper stops if it detects a change to the target.

The [offscreen macOS measurements](PERFORMANCE.md#correction-latency-on-apple-silicon)
cover plain and rich AppKit text views. Inserting the missing `r` in
`keyboad Next` can leave the caret just after the `r`. Restoring it to the
end of `Next` keeps subsequent typing in the right place.

## Experience and decisions

- **Ordinary typing:** Space checks a finished word. Confidence protections keep
  valid words, names, saved exceptions, and ambiguous text unchanged. Slow search
  previously ran inside capture; incoming text could also discard its result.
  This timing dependence was the main remaining reason to pause or stage an
  example. Automatic search now runs on a worker, with bounded continuation
  described below.
  Using Shift to capitalize the next word no longer cancels that pending check.
- **Visible replacement:** keeping a shared prefix already reduces deletion.
  On macOS, typing during a replacement previously ruled out the native edit
  path and forced paced erasure/replay. Native replacement can now include that
  tracked suffix. Windows also prefers its existing verified Edit/RichEdit
  replacement before keyboard fallback. Exact text matching protects surrounding
  text; unsupported controls retain their fallback behavior.
- **Undo and trust:** double Ctrl restores a correction, but converts an unchanged
  word. That overload remains a discovery cost. Existing help leads with undo;
  a separate undo-only key remains optional. Undo preserves tracked spaces and,
  in supported native fields, up to 32 following characters. One rejection
  suppresses the word for the session. Repeated undo does not write a permanent
  exception. Choose Ignore to save one. With personalization enabled, rejecting
  a learned correction also reduces the evidence for that pair.
  Continued typing while a verified undo is queued is preserved in that edit.
  If a tracked Space has already finished the word, the next word needs no warmup.
  Recent corrections provides inspection, Ignore word, and Allow again.
  Expiring correction undo no longer removes explicit help for the latest fully
  tracked word finished during that replacement. Undo-only remains a no-op there.
- **Spelling alternatives and completion:** these are explicit requests, not a
  prerequisite for automatic correction. macOS previews choices without changing
  the document. Windows/Linux cycle actual replacements, which remains visible
  friction. Returning to the original choice protects that occurrence from
  autocorrection. Existing rollover support avoids requiring the preceding letter
  or Space to be released first.
- **Manual layout recovery:** double Ctrl can convert an unknown word before or
  after Space. Selection rescue covers supported editable controls. Repeating a
  conversion restores it without saving an exception. Neither feature requires
  lowering automatic confidence or collecting more typing data.
- **Editing:** fresh words after clicks or focus changes need no warmup word.
  Backspacing into the last tracked word, accepting original suggestions, and
  continuing after conversion/undo retain their existing regression coverage.
  Words finished while another replacement is landing now remain available to
  suggestions and Backspace; the earlier correction stays independently undoable.
  Navigation into unknown text still requires a boundary; correcting an arbitrary
  captured fragment as if it were a complete word could damage existing text.
- **Startup and feedback:** practice is already opt-in. Required permission and
  keyboard setup stay available. The first correction hint teaches normal typing
  and undo once; ordinary corrections do not open dialogs or notify repeatedly.
  No new tutorial, gesture, setting, notification, or dependency was added.

## Continuous typing changes

Automatic dictionary work uses one reusable worker and up to 32 queued checks.
Capture continues tracking text and cancellation while search runs. Checks expire
when they can no longer safely target the caret. The tracked
unchanged word is available immediately for explicit gestures, without waiting
for dictionary search.

Extra spaces no longer discard an otherwise current result. On supported macOS, Windows,
and Linux AT-SPI native fields, a same-layout spelling correction can also survive up
to 32 freshly typed following characters, including spaces. The complete expected
suffix must match before a native edit. The later text stays intact, its unfinished
word remains tracked, and undo restores the original correction while preserving
that suffix. Native layout queries run outside the typing-state lock.

The follow-up review found that further input after planning a verified edit
still caused it to be refused. Verified correction and undo now include the
buffered input in both the expected suffix and the replacement. This removes
another reason to wait for correction or undo to finish. The source layout is
captured explicitly: restoring a layout must not reinterpret earlier typed text.
If later text cannot be matched under that source layout, the edit is declined.
After a layout-changing undo, old-layout key positions are discarded; a trailing
Space permits fresh typing immediately, otherwise tracking resumes at the next
boundary. The same boundary rule removes the unnecessary warmup after a verified
undo whose suffix already ends in Space, or receives Space while queued.

Reviewing the resulting editing flow exposed stale finished-word tracking:
replacement completion rebuilt its editable tail from the earlier corrected word,
even when the user had already finished a later word. Suggestions could silently
refuse to run, and Backspace could recover keys that no longer described the word
on screen. Replacement completion now retains the latest bounded finished word
from the known prefix and buffered typing, separately from correction undo. This
also handles Space finishing a completion or manual conversion before it lands.
Unknown leading fragments, overlong words, and keys from a restored layout remain
untrusted. No additional history or native text reads were introduced.

Another review found that ordinary capitalization was counted as a separate
action during automatic search. Pressing or releasing Shift could discard the
previous word's spelling fix, or lose the first capitalized letter while a focus
query was pending. Shift used for typing now leaves those snapshots current;
captured letters retain their original case. A deliberate configured Shift tap
still cancels stale automatic work and takes priority, including passive previews.
Command modifiers and modifier combinations retain their cancellation behavior.

The next pass separated explicit word help from correction undo expiry. After
more than 32 characters arrived during replacement, undo was correctly dropped,
but its action record also disappeared. Completion, spelling alternatives, and
layout conversion then refused the latest finished word despite its captured
keys still being available. That word is now retained as an unchanged-word action
only when it is fully tracked and ends at the caret. The older correction's undo
window is unchanged; undo-only cannot convert this word, and a queued expired undo
cannot consume its action. Typing another word, navigation, submission, and unsafe
focus still end the old opportunity to act. No background text reads were added.

The next pass removed the pause between two finished words. A fast typist who
finished a second word while the first word's search was still running
previously lost the first correction and kept only the newest check. Bounded
tracked presses now reconstruct everything typed after a checked word —
extra spaces, an unfinished word, or whole finished words — verified against
the checked word itself, with the deletion-tail calculation retained for
edited and reconstructed words. On verified native fields, the first
correction preserves the intervening text verbatim and keeps the latest
finished word's tail, so its own check lands immediately after. Unverified
backends still decline the extended edit rather than erase blindly, and the
32-character following bound is unchanged.

Deletion, command-modifier presses, deliberate shortcut taps, navigation, clicks,
Enter, focus/layout changes, disabled correction, secure input, application restrictions, and suffix
overflow still reject stale results. A native text mismatch never falls back to
blind deletion for a delayed correction. Confidence thresholds and saved learning
policy are unchanged.

## Limits that still matter

1. **Submission:** Enter may send a message or execute a command. It cancels
   pending work and is never erased or replayed. A final word submitted without
   Space may remain uncorrected.
2. **Unavailable native context:** delayed edits across following letters require
   verified native replacement. Linux supports this in accessible AT-SPI
   editable controls; inaccessible and unsupported controls decline it.
   Ordinary correction and spaces-only replay retain their existing paths.
3. **Later layout changes:** following letters are not speculatively
   reinterpreted under another layout. A finished word inside the following
   text is preserved verbatim on verified fields and checked after the
   earlier correction; unverified fields keep only the newest correction.
   Extremely fast input or slow accessibility services can still cause misses.
4. **Pasted or pre-existing text:** selected-text rescue is explicit and bounded.
   Reliable caret context is needed before expanding automatic edits into unknown
   text. No document scanning was added.
5. **Everyday recall and native feel:** synthetic examples do not establish how
   often real users benefit or how native applications redraw. Further evaluation
   should use voluntary ordinary mixed-language drafts, jargon, immediate
   submission, navigation, and continuous typing. Record misses separately from
   wrong replacements; do not lower confidence merely to make demonstrations fire.

## Verification

The new continuation regression failed before the fix with no correction scheduled.
It now covers English and Hebrew, delayed search and final focus replies, extra
spaces, the 32-character bound, suffix-preserving undo, and correction of the next
word. Capture returns while a search is deliberately stalled. Companion cases
exercise stale-result cancellation, native text mismatch, an unverified backend,
and expiration of queued work beyond the tracked suffix.

The follow-up regressions also failed before their fixes: queued typing prevented
a correction, and the first fresh typo after undo was left unchanged despite a
known Space boundary. Tests now cover English/Hebrew queued correction and undo,
letters and separators, literal text across layout restoration, rejection of
stale buffered text and unsafe context, and refusal by an unverified backend.

The finished-word regression initially failed because completion could not be
scheduled after a later word was typed during replacement. It now covers English
and Hebrew completion, explicit spelling, Backspace, unchanged correction undo,
one or three spaces, words captured during search or replacement, passive preview
acceptance, and manual conversion. Safety cases reject unknown leading fragments
and overlong words while allowing a later fully captured word after a boundary.

The capitalization regression initially failed with no correction scheduled.
It now checks both Shift keys during search and final focus validation, release
before or after planning, exact undo of the capitalized suffix, and a delayed
focus reply for the first capitalized letter. Companion cases check direct and
passive spelling/completion, a remapped Shift action, an unbound Shift key,
Ctrl+Shift, and both Shift keys together.

The undo-expiry regression initially failed because no completion was scheduled
after an ordinary sentence was typed during replacement. It now checks English
and Hebrew completion, explicit spelling, conversion and undo, direct and passive
offers, queued undo-only, one or three spaces, and the exact 32/33-character
boundary. Companion checks reject stale focus, secure or excluded targets,
navigation and submission, and keep actions on freshly typed text at the caret.

The queued-words regression initially failed because only the newest word
corrected when a second finished word arrived during the first search. It now
checks that both words correct in order on verified fields, that a valid
first word still leaves only the second correction, and that unverified
fields, backspace recovery, unmapped keys, and stale focus/navigation
cancellations behave as before. Companion coverage includes a finished word
arriving during final focus validation.

Existing tests cover automatic layout/spelling, explicit suggestions, passive
preview acceptance, manual conversion, selection rescue, exclusions, learning,
editing, and replay. The full run passed 416 unit tests and six CLI tests, with
12 tests intentionally ignored; the macOS main/worker input-source check also
passed. Clippy passed for macOS, Linux, and Windows with Rust warnings denied.
Windows resource embedding could not run because the resource compiler is absent;
the Windows check is static analysis, not an executable or desktop trial.
Formatting and whitespace checks passed.

Native desktop trials remain necessary: simulations and
cross-target checks do not establish application compatibility or typing latency.
The installed app was not replaced or restarted during this review.


## Cross-platform follow-up (2026-11-08)

The ten-commit review covered asynchronous automatic search, continued typing,
Shift capitalization and rollover, stale focus replies, Backspace recovery,
finished conversion cleanup, retained suggestion choices, and queued edits.
The decision and editing-state changes already live in the shared engine and
therefore compile for every OS. The missing parity was in native adapters:

- Linux previously rejected every verified delayed correction and extended undo.
  AT-SPI now verifies only the captured suffix before a native edit, preserving
  following text literally even when undo restores another layout. The helper
  is attempted automatically when available; explicit disabling still wins.
- The helper's PyGObject text read dispatched to the wrong interface. Explicit
  `Atspi.Text.get_text` fixes suffix reads and existing selection rescue. Startup
  now seeds the already-focused control, and synchronous validation refreshes its
  state rather than relying on undispatched focus events.
- The compositor identifies the window and application. A known AT-SPI control
  is also part of the capture identity. A missing or changed control can cancel
  the edit even if the same word appears in both fields. Helper contention can
  therefore cost a correction. With no control at either check, ordinary keyboard
  delivery still depends on window focus and input events.
- Concurrent layout refreshes could turn a confirmed layout into an unknown
  answer while a correction was switching layouts. Refreshes retain the last
  confirmed cache entry; overlapping fresh queries can return their own native
  answer without repopulating an overtaken cache. Actual invalidations and newer
  completed answers still take precedence.
- Linux kernel replay waits run before a layout switch. Pre-edit aborts restore
  the previous layout when context remains valid. No rollback is claimed after
  an edit might have begun. Hyprland and Sway additionally synchronize the
  injector's own layout group using its own layout order before keycode replay.
- Windows keyboard fallback now rejects native selections and password/read-only
  controls, and checks that its replay suffix has not grown before `SendInput`.

AT-SPI has no atomic replace-range operation. A second read of the bounded
selection or suffix catches same-length changes during the first read, such as
host autocorrection. A race after the final check remains possible.
When both operations are needed, insertion precedes deletion, with
range, caret, and focus checks. A verified rollback removes the inserted text
when continued typing interrupts the edit. An uncertain native edit never falls
back to counted key deletion. Keyboard-only Linux controls still cannot promise
atomic replacement during simultaneous physical input. GNOME Wayland still needs
its live-layout extension; other sessions retain their respective native backend.
These changes do not make macOS's passive candidate strip available on Windows
or Linux, and do not establish compatibility with every application.

The disposable Hyprland/GTK harness now covers delayed suffixes, correction undo,
layout results, a deliberately mismatched injector layout, and helper-disabled
fallback. It resets external IPC changes only after the documented cache TTL,
and refuses repeated undo trials that would intentionally suppress their own word.
It preserves the original focused window/layout and can optionally restore a
previously running standalone binary. No installed binary is replaced by tests.


Follow-up validation: 462 unit tests and eight CLI tests passed; 11 unit tests
were intentionally ignored. All 27 Python checks and both JavaScript fixture
suites passed. Formatting, whitespace checks, and Clippy with Rust warnings
denied passed for Linux, macOS, and Windows. The Windows resource compiler is
not installed here, so resource embedding was skipped; that target was checked,
not run. macOS dependencies also report an existing future-compatibility warning.
A process-identity test exposed a fork/exec timing race under the full suite;
its fixture now waits for the unrelated executable before asserting identity.

The final uninstrumented Linux release passed all 31 Hyprland/GTK trials:
16 spelling corrections with a deliberately mismatched injector group, six
queued layout conversions, six delayed spelling corrections with next-word
typing, and three individual undo trials (native layout, keyboard layout, and
extended spelling). Each undo trial checked both restored text and layout.
All eight release CLI tests passed as well. Other native desktops and
applications still require their own runtime trials. The installed binary and
desktop configuration were not replaced.

A release stress trial additionally exposed a safe keyboard-fallback miss when a
queued Space enlarged the replay suffix between snapshot and the first write.
Linux now retries this case at most three times, only before any destructive call
and only for a growing spaces-only suffix. Partial edits, letters, submission,
focus changes, and stale generations cannot enter that retry path. Runtime help
also describes Linux extended undo and automatic helper discovery consistently.

Queued evdev input also requires reader-side coordination. Readers publish an
unwind-safe pending count while dispatching a fetched batch of presses, repeats,
or lock-state updates. Native preparation, keycode snapshots, and pre-edit retries
wait for dispatch to finish. Release-only batches do not participate: an unrelated
key-up must not interrupt a replay that already started deleting. Physical holds
remain independent of this barrier, so verified native edits need not wait for
the user's fingers. A regression covers pending batches, their completed suffix,
and cancellation while waiting.

Injector confirmation also accepts Hyprland's older `active_keymap` metadata
without requiring the newer numeric group field; the parser regression covers
both formats and independent injector layout ordering.

## Linux replacement latency follow-up

Native text edits previously waited for the physical trigger Space even though
they never press that key. Preparation now pins an editable AT-SPI target before
the layout switch and skips unnecessary release waits. A refused native request
cannot fall through to keyboard replay whose physical keys were not prepared.

An optional compositor virtual keyboard provides literal Unicode delivery in
supported single-seat Wayland sessions, including the tested Hyprland session.
It excludes held printable positions, preserves lock state, confirms each keymap,
and retains focus, generation, layout, and capture checks before sending keys.
It uses neither clipboard contents nor an external typing process. Generated
maps include an unused final keycode for GTK binding discovery and identical
literal symbols in all four XKB groups so subsequent global layout switches do
not fail. Hyprland/Sway layout discovery ignores this internal map. Native
suffix edits remain preferred; other sessions retain safe kernel replay.

Queued trials also exposed an existing miss before injection: a reader can count
a Space, release the state lock for focus I/O, and finish updating its deletion
tail later. The automatic worker could mistake that partial state for obsolete
text. Both worker snapshots now wait for an already-fetched batch to finish,
then acquire a consistent state guard. A deterministic regression pauses the
physical Space inside its focus check, both during search and during final
worker validation. Real cancellations still decline the edit.

See [replacement measurements](PERFORMANCE.md#linux-replacement-delivery) for the
controlled release comparison and scope. The compositor route is optional:
`wayland_input = false` / `RECAST_WAYLAND_INPUT=0` disables it independently of
AT-SPI. These changes do not establish native Windows or macOS performance.

Final validation passed 469 unit tests and eight CLI tests (11 intentionally
ignored unit tests), 27 Python checks, both JavaScript fixture suites, formatting,
and all-target Clippy for Linux, macOS, and Windows with warnings denied. The
Windows resource compiler remains unavailable here; that target received static
analysis only. All eight release CLI checks and all 39 final Hyprland/GTK release
trials passed. Physical Caps Lock was unavailable because this desktop remaps the
key; generated XKB maps were checked with libxkbcommon instead.
