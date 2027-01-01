<p align="center">
  <img src="assets/recast-icon.svg" width="128" height="128" alt="ReCast logo">
</p>

<h1 align="center">ReCast</h1>

ReCast runs in the background and fixes English/Hebrew keyboard-layout mistakes
as you type. It switches layouts and replaces the mistyped word, corrects English
and Hebrew spelling, and offers word and phrase completion and custom abbreviations.
Everything runs locally, with dictionaries embedded in the executable. Your
clipboard is never touched.

## Try one line

Open **Help > Practice correction and undo** or choose **Practice correction and undo**
in the Linux window. With the default shortcuts and the English keyboard active, keep the
cursor in the same field throughout.

1. Type `akuo` and press **Space**. ReCast writes **שלום** and switches to Hebrew.
2. Tap **Ctrl** once to preview `akuo`. Tap again within half a second to restore
   `akuo`, the space, and the English layout.
3. Type `keyb` and tap **Right Shift**. On macOS, press **Space** to accept the highlighted
   `keyboard`. Windows and Linux insert it directly.

Keep a word exactly as typed with **Shift + Space**. For immediate undo with one tap,
open **Settings > Shortcuts** and review the suggested Ctrl keys.

To try ReCast on a whole passage, choose **Review draft… > Try example**.
Select the changes you want and copy the result. [Draft review](#review-a-draft)
also works from the command line.

## How it works

ReCast checks words when you finish them with Space, preserving trailing punctuation.

Mint marks the part that changed. For example, correcting `recieve` highlights
the **ei** in rec**ei**ve. If a letter disappears, ReCast marks a neighboring
letter. A layout fix highlights the whole word. An **EN** or **HE** badge
appears when the keyboard switches.

With the default shortcuts, tap **Ctrl** once to see the original word in amber
without editing anything. Tap again within 500 ms to undo. Amber briefly marks
the restored word. The optional single-tap undo shortcut skips the preview.
ReCast skips visual feedback for text containing control characters or hidden
direction markers. This display check leaves the underlying undo action alone.

The tint fades within 650 ms, sooner if you keep typing. With reduced motion
enabled, supported desktops show a brief static cue. All indicators let clicks
pass through and leave document formatting untouched.
This works in macOS accessibility editors, Windows Edit/RichEdit
controls with UI Automation, and [Linux AT-SPI editors](integrations/README.md#correction-feedback).
ReCast skips the tint for keyboard-only replay or missing word bounds.

Automatic searches run off the keyboard capture thread, so a slow lookup does not
hold up your next keystroke. Supported macOS, Windows, and Linux AT-SPI fields can apply a
fix after up to 32 following characters when the full suffix matches. If the next
word has started, ReCast can fix earlier wrong-layout text while preserving the
following text and keeping the current keyboard layout. Extra spaces also preserve pending
correction. Words finished while a search or replacement is running keep their
checks in typing order, within the same bounded suffix. This includes words
started before a replacement and finished during it; no pause between words is needed.
Navigation, submission, and layout changes still cancel stale work.
It uses the current keyboard layout, dictionary matches, and word frequency to decide
whether to rewrite them. Each word gets one rewrite or none; capitalization and
the terminator are preserved. Spelling corrections match the whole original word
so a host application's own correction cannot be mistaken for the tracked typo.
On macOS, if the system reports only a window or application, ReCast asks
the active app for its focused control. It can also request editor accessibility
when the caret is missing. These checks apply across apps. ReCast replaces
text only after accessibility confirms the exact selection. When an editor
exposes a read-only range, ReCast can select the word using Shift and arrow
keys. When the editor omits its full text or the
document exceeds 64 KiB, ReCast can verify just the tracked text through the
editor’s range API. Unverifiable edits are skipped. On macOS, `recast --status`
reports the last word edit’s verification stage without including typed text.
Windows native Edit/RichEdit controls also decline keyboard fallback after a
failed native match. Linux honors an explicit password-field refusal from its
accessibility helper. For native Linux edits, ReCast checks both the affected
text and the change in character count before deleting the original. This
protects adjacent repeated words when an editor overwrites text on insertion.
Cycling suggestions and undo also match the whole word; undo restores exactly
what you typed.
Enter clears typing context. It dismisses a macOS preview or keeps the suggestion
already inserted on Windows and Linux. It never starts an automatic rewrite or
replays Enter, because that key may send a message or execute a command.
A confident English or Hebrew spelling fix can also correct a
wrong-layout word in the same replacement. Combined Hebrew repairs preserve
source punctuation and protect known English words, common names, ALL CAPS,
and saved exceptions. A confident English spelling repair takes precedence.

Spelling also checks missing, extra, or wrong first letters in longer words,
including combined opening mistakes (`xocmputer` → `computer`) and additional
mistakes later in the word (`ommunicaton` → `communication`). Missing, repeated,
extra, swapped, and wrong letters are checked throughout the word. A single
stray ending letter can recover the unchanged base (`computerx` → `computer`).
Words of eight or more letters can use the three-edit budget; six-letter words
can recover multiple cheap slips. Shorter tokens keep their existing limits.
These fixes also work when typed in the Hebrew layout.
Three-letter ordering slips such as `tounge` → `tongue` and `probeml` → `problem`
use the two-edit budget. The reviewed short transpositions `teh` and `hte` become
`the` in English; valid Hebrew readings remain protected when typing in Hebrew.
Layout correction also recognizes English contractions and possessives such as
`don't`, `I'm`, and `keyboard's`, preserving capitalization and punctuation.
Layout correction recognizes unlisted Hebrew words with supported
one- through four-letter prefixes, such as `במקלדת`, `ושלמקלדת`, and `וכשהמקלדת`,
when the stem is a ranked dictionary word and the English reading is not a known word or common name.
Conservative spelling keeps its existing single-edit limit.

Spelling corrects recognized apostrophe forms by checking their stem and preserving
the suffix (`recieve's` → `receive's`). Valid forms and saved word exceptions remain
protected; arbitrary internal punctuation and digits are not spelling inputs.

Spelling correction protects frequency-attested dictionary words, curated
technical terms, ALL CAPS, and tokens containing
digits or internal punctuation. It uses word frequency and weighted typo costs;
the previous finished word can resolve close candidates using bounded phrase
evidence. Keeping the original token also competes with a replacement: frequency
evidence, short unknown words, and trusted compound components can prevent an
otherwise unique suggestion from winning. An unranked dictionary word such as
`stagy` now needs stronger evidence to change to a common word such as `stay`.
Short dictionary words such as `juts` get extra protection when a suggested
spelling changes consonants or letter order. A layout switch that would turn
the last letter of a valid word into punctuation, as in `נואף` becoming `but;`,
requires a recent run in the other language.

For Hebrew inputs of five or more letters, ReCast gives a small preference to
directly ranked words recovered by removing a repeated key or fixing a final
form. Candidates must first pass the usual edit and frequency limits.
`recast --explain WORD --layout he` shows the discount and competing scores.

You can still request spelling alternatives manually. Reviewed nonword misspellings remain
repairable even when the broad layout dictionary contains them; valid rare words
and regional variants are not added to that reviewed list. Regular inflections
reuse those reviewed errors only when the corrected form has dictionary and
frequency evidence (`langauges` → `languages`, `accomodating` → `accommodating`).
Long dictionary derivatives missing from the frequency sample can use a discounted
rank from a common dictionary stem, restricted to a doubled-letter repair or
transposition (`mispelling` → `misspelling`). Correction details identify this
inferred rank separately from observed frequency ranks. Unfamiliar names or
jargon can still get unwanted fixes. When competing candidates remain too close,
ReCast leaves the word unchanged. Undo, ignored words,
and Conservative spelling give you control.
Navigation, mouse clicks, and focus changes cancel stale corrections where detected.

## Install

Enable **English and Hebrew keyboards** in your OS settings. Their order does not matter.

The release workflow produces these self-contained downloads; check
[GitHub Releases](https://github.com/orisup1/recast/releases) for available builds:

| File | Platform |
| --- | --- |
| `recastLinux` | Linux x86-64 |
| `ReCast.exe` | Windows x86-64, Windows 10+ |
| `recastMac` | macOS, Intel and Apple Silicon |
| `ReCast.app.zip` | macOS app bundle, Intel and Apple Silicon |
| `recast@orisupino.shell-extension.zip` | GNOME Wayland keyboard-layout integration |
| `recast-<tag>-source.tar.gz` | Exact source used to build the release |
| `hspell-1.4-source-materials.tar.gz` | Hebrew dictionary and generator sources |
| `LICENSES.txt` | Application and bundled dictionary notices |
| `SHA256SUMS` | Download checksums |

For a source build, install Rust/Cargo, clone this repository, and run the commands
below from its root. No separate dictionary installation is needed.

### macOS

For a downloaded app, extract `ReCast.app.zip`, move the app to `/Applications`,
and open it from Finder. To build and install the app from source:

```bash
make app
```

Run `make bundle` to build, sign, and verify the app in
`target/bundle/ReCast.app`. Local builds use ad-hoc signing by default.
Set `CODESIGN_ID` to your Developer ID Application identity to sign with that
certificate.

Setup opens on first launch or whenever a requirement is missing. It checks
**Accessibility** and both keyboards, links to System Settings, and offers
**Check again**. Keyboard capture uses an active session event tap authorized by
Accessibility, so a separate Input Monitoring grant is not required.
If ReCast is missing from Accessibility, click **+**, then **Cmd+Shift+G**, and enter
the exact path shown in setup. **Show ReCast in Finder** reveals that copy.
Quit and reopen ReCast if permission changes require a relaunch.

For a release smoke test, use a fresh macOS account, install the downloaded app
in `/Applications`, and grant only Accessibility. Leave Input Monitoring off.
Enable English and Hebrew keyboards, reopen ReCast, and verify correction, undo,
and completion in TextEdit. Quit and reopen once more to check that access persists.
Automated tests cannot verify macOS privacy grants for a downloaded app.

Use **Settings > General > Start at login** in the menubar app for autostart. Alternatively,
`make service` installs a bare binary with a launchd LaunchAgent;
`make service-uninstall` removes that service. Terminal-launched binaries may have
permissions attributed to the terminal rather than ReCast.

Once setup is complete, keep typing in your usual apps. No practice exercise is
required. Optional **Practice correction and undo** is available from **Help**
in the tray or the Linux controls. The tray app still opens keyboard setup when
a required keyboard is missing.
Practice shows one step at a time, follows your shortcuts, and adapts the completion
example to your minimum prefix length. On macOS and Windows, it checks for both
keyboards and links to keyboard setup. When correction is paused, you can resume
in the exercise. Enabling correction or completion here also enables it in your apps.
The keyboard engine confirms each successful step. Practice does not train word exceptions or personalization,
consume the first-correction hint, or change correction counts. Saved word rules
and your enabled settings still apply. Linux practice requires a desktop that
can identify the active application; its field is disabled otherwise.

### Linux

ReCast reads keyboards through `evdev`. Corrections prefer verified AT-SPI text
edits, then direct compositor input when the Wayland virtual-keyboard protocol
is available (including supported Hyprland/Sway sessions), then `uinput` replay.
The first two routes can replace text while Space is still held; kernel replay
waits for conflicting physical keys to be released. Set `wayland_input = false`
or `RECAST_WAYLAND_INPUT=0` to disable compositor input.
Your user needs access to both devices. Add yourself to the `input` group, then
log out and back in:

```bash
sudo usermod -aG input "$USER"
```

To try the downloaded executable after logging back in, run
`chmod +x recastLinux` and `./recastLinux --window` from its download directory.
For a source-based install with automatic startup, run `make service` from the
repository. This builds and installs `~/.local/bin/recast` and starts a systemd
user service. Ensure `~/.local/bin` is on your `PATH`.

```bash
systemctl --user status recast
journalctl --user -u recast -f
systemctl --user restart recast
make service-uninstall
```

Layout backends support Hyprland, Sway, KDE, GNOME on X11, and X11.
GNOME Wayland additionally needs the optional ReCast Shell extension for live
layout queries and switching. GNOME/KDE Wayland focused-app detection uses the
automatically detected AT-SPI helper. See [Linux desktop integration](integrations/README.md)
for dependencies, setup, supported controls, and limitations. Missing live layout
or required focus information pauses edits; saved GSettings values never confirm a switch.

macOS compares the current layout's actual key output with ReCast's physical
mapping. Linux accepts standard US and Hebrew XKB layouts and rejects unknown
variants, including Dvorak, Colemak, and dead-key layouts. Localized KDE layout
names that cannot be verified are also declined. Custom remaps that keep a standard
layout name cannot be detected by the Linux name check. Status reports unsupported
variants; select compatible layouts to resume.
Disconnected keyboards are detected automatically; ReCast waits for reconnection.

### Windows

Run `ReCast.exe` for the tray app. **Settings > General > Start at login** registers it in the per-user
Run key. The checkbox also recognizes and toggles the Scheduled Task installed
from source, preserving its recovery settings. To build, install, and register a
logon Scheduled Task from source:

```powershell
.\deploy.ps1 -Target service
```

The default install directory is `%USERPROFILE%\.local\bin`.
Use `-Target service-uninstall` to remove the task, or `-Target help` for all targets.

## Controls

The gestures below are defaults. **Settings > Shortcuts** lets you change or disable
each one. Choose a left or right Ctrl or Shift key for suggestions or the double-tap
action. The double tap also supports **Either Ctrl**. Help, status, and practice
show the new bindings immediately. Each suggestion key needs its own free key.
Choose **Swap suggestion keys** to exchange them in one step. Choose it again
to switch back.
Only bare taps shorter than 300 ms count; double taps must finish within 500 ms
of each other. Holding a modifier or using it in a chord keeps its normal behavior.
Completion, spelling-suggestion, and Ctrl action taps tolerate the last letter
or Space still being released; pressing a new key under Ctrl remains a normal
keyboard shortcut. Rapid suggestion taps while an offer is landing are processed
in order. Typing, cursor movement, or a focus change cancels queued steps.
On every platform, suggestion search runs off the keyboard capture thread, so
slow lookups do not hold up your next keystroke. Rapid taps during a search are
queued; typing, adding spaces, navigation, or changing shortcuts cancels stale
results before they can edit your text.
When a correction fails before editing starts, typing in the same field and
layout stays tracked. The same gesture can retry the tracked word without
retyping it.
After cursor movement, an explicit request can complete, correct, or convert the
keys typed since that movement. Previously existing text stays untouched;
clicking or starting in a newly focused target allows the first freshly typed
word to be corrected automatically. No warmup word or Ctrl double tap is needed.
Late focus or empty-field replies from an earlier cursor context cannot discard
typing or cancel a correction in the new context.
Keyboard navigation and deletion into untracked text still suspend automatic
correction until a word boundary, protecting incomplete editing fragments.
Erasing an unfinished next word and its preceding spaces keeps the previous
tracked word available for editing and correction.
Words finished while another correction lands also remain available for
suggestions and Backspace editing; undo still restores the earlier correction.
On verified native fields, a word finished while an earlier search is still
running is preserved by that correction and then corrected itself, so two
typos in a row need no pause between them.
When the earlier correction's undo window expires, explicit suggestions and
layout conversion can still use the latest fully tracked finished word.

| Action | Gesture or control |
| --- | --- |
| Keep the current word once | Hold either **Shift** and press **Space**. Skips automatic correction and expansion for this occurrence only. On macOS this also dismisses a pending preview. |
| Request spelling alternatives | Tap **Left Shift** before or after Space; on macOS, preview choices in a quiet caret strip, repeat to advance, type or Space to accept. Windows/Linux cycle replacements directly. |
| Complete an English or Hebrew word or phrase | Tap your completion key (**Right Shift** by default) before or after Space. On macOS, preview choices, repeat to advance, then type or press Space to accept. Windows/Linux cycle replacements directly. |
| Reconsider an unchanged word | Tap **Ctrl twice** immediately, before or after its Space |
| Rescue selected text (supported controls) | Select text in an editable field, then tap **Ctrl twice**; repeat to restore it |
| Convert an unchanged last word to the other layout | Tap **Ctrl twice within half a second**, even for unknown words |
| Undo the latest correction or completion | Tap **Ctrl twice**, or use the optional single-Ctrl undo shortcut |
| End a word’s session pause after undo | Choose **Resume word** in Recent corrections, or select it on dashboard tab **2** and press **u**. |
| Allow an ignored word again | Choose **Allow again** beside it in Recent corrections, or edit Settings > Word rules |
| Enable/disable or pause | Tray/menubar, Linux control window, or terminal dashboard |
| Inspect or ignore a correction | Open **Recent corrections…** in the tray, then choose **Details** or **Ignore word**; in the Linux window, expand a correction and choose **Ignore this word**. **Allow again** reverses ignoring. Save failures appear beside the action. |
| Inspect live activity | **Help > Start live log…** in the tray/menubar, or **Live log…** in the Linux control window |
| Review gestures | **Help > Typing shortcuts** in the tray, or **Typing shortcuts** in the Linux control window |

Double-Ctrl undoes the latest automatic correction, abbreviation expansion, or
completion, restoring the original text or prefix. If the last word was unchanged,
it converts the word to the other keyboard layout, even if neither reading is a
dictionary word. Conversion works before or after Space and preserves the
separator. Repeating a manual conversion converts the word back without changing
saved exceptions or training spelling replacements. Up to 32 extra spaces preserve
correction undo and explicit suggestions, and are restored with the original word. Enter or moving the cursor ends the opportunity to act on a finished word.
On supported macOS text fields, Windows native Edit/RichEdit controls, and Linux
AT-SPI editable controls, undo also survives up to 32 following characters.
Those characters are preserved verbatim; the text before the caret must still
match. Controls without native suffix support retain undo across spaces only.
In controls that verify the text, repeat Double-Ctrl to undo consecutive
automatic spelling corrections in the same layout, newest first. Each earlier
undo requires the restored text and everything following it to match within
the same 32-character limit. ReCast never sends blind Backspaces for an
earlier undo. Layout changes, manual choices and unverified edits break the chain.
Linux automatically tries AT-SPI when available; `desktop_helper = false`
disables it. Its multi-call edits and keyboard fallback have the limitations
described in [Linux desktop integration](integrations/README.md).

On macOS, requested suggestions appear in a compact strip near the caret.
The sentence and keyboard layout stay unchanged while you browse. Each page
includes an option to keep your original text. When space is tight, this option
reads **Original** or **Keep**. Choosing it makes no edit, trains no rule and
counts no correction. Typing (including punctuation) or Space accepts the
highlighted alternative. ReCast holds the accepting key until
the edit finishes, then delivers it once, even if the editor refused the edit.
For example, accepting `keyboard` after `keyb` can append `oard` before the
editor receives your Space. Enter cancels the preview and reaches the
application once, unchanged. This keeps send and execute actions under
the application’s control. Escape, Backspace, navigation, command chords,
clicks, focus changes, pause and disable dismiss the preview. Holding Shift for
capitals still works. The strip follows your configured keys.
The labels stay in place as you cycle through a page. If you type while another
highlight is pending, ReCast uses the choice already shown. Long suggestions
shorten in the middle so you can compare their endings. Short choices retain
their width when space allows. Enabling Increase Contrast or Differentiate
Without Color adds an outline around the selected choice.
Near the bottom edge, the strip opens above the caret to keep your text visible.

The strip anchors to the caret, the preceding character, or an accessible
single-line search field such as Spotlight. If no anchor is available, macOS leaves text untouched
instead of opening an unanchored window. Unsupported individual accessibility
notifications do not prevent the strip; application switches still dismiss it.
Spotlight replacements validate the typed suffix and update its search field
directly, preserving earlier query text and discarding only its selected inline
autocomplete suffix. If safe field access is unavailable, no Backspaces are sent.
Windows and Linux retain their existing direct replacement cycling; passive native
candidate strips are not implemented there. Native appearance and accessibility
support vary by application.

The optional single-Ctrl shortcut only undoes corrections. It never converts unchanged words or removes saved exceptions. If it shares the action
key, the single-tap action waits half a second so double taps take priority.
The double-tap action can still be remapped or disabled in Settings.

By default, selected-text rescue converts physical English/Hebrew key positions,
without dictionary checks. The first English or Hebrew letter determines the
source layout; select one language at a time for predictable results. Spaces,
line breaks, digits, and unmapped characters are preserved. Converted text stays
selected, and double-Ctrl again restores the exact original, including case.
It leaves the clipboard and keyboard layout untouched. macOS requires writable
Accessibility selected-text and range attributes. Windows supports native Edit and
RichEdit controls with UI Automation selection access. Linux uses the auto-detected
AT-SPI helper in supported editable controls. Password, read-only, and unsupported
controls are skipped. Selections are limited to 64 KiB of UTF-8 text. Selection
undo restores the original text; it does not promise to restore rich formatting.
Linux AT-SPI replacement requires multiple calls: an interruption after insertion
can leave both texts rather than risk deleting the original. See the
[integration limits](integrations/README.md).
App exclusions, pause/disabled state, and Secure Input still apply.

**Complete a phrase**

Type `Good`, press **Space**, then tap **Right Shift**. The first choice is
`Good morning`. On macOS, start typing the next word to accept the highlight.
Windows and Linux insert the choice immediately. The space you already typed
stays after the phrase. Double-tap **Ctrl** to undo the whole completion.

| Type | Request completion | First choice | Second choice |
| --- | --- | --- | --- |
| `Good` | Before Space | `Goodbye` | `Good morning` |
| `Good` | After Space | `Good morning` | `Goodbye` |
| `תודה` | After Space | `תודה רבה` | `תודיע` |
| `keyb` | Before Space | `keyboard` | `keyboard layout` |

These examples use the default settings and bundled vocabulary.
**Settings > General > Live preview** shows the first page after Space
for `good` and `תודה`.

The [phrase list](src/complete/phrases.txt) covers conversation, correspondence
and technical terms in both languages. In Full correction mode ReCast can use
the words you just typed to finish a longer phrase. For example, after
`let me` and Space, the choice `me know` completes `let me know`. Only the word
at the cursor changes. Manual only mode offers phrases without using earlier
words. No phrase appears automatically when you press Space.

Try typing `looking fo` or `יום הו` and tapping **Right Shift**. In Full mode,
ReCast can offer `forward to it` or `הולדת שמח` from the preceding word, even
when a different word ranks first. This works from two letters by default.
Keep typing through `looking for` and the phrase remains available. Pressing
Space confirms `for` and gives priority to phrases such as `for example`.

Before Space, the leading word stays first when one is available. A literal
prefix of at least four letters can also offer a phrase beginning with that
leading word. After Space, an exact phrase starter takes priority. A configured
abbreviation for the same input takes precedence in either position. Phrase
suggestions respect the minimum completion length and use the current language.
To keep word completion and abbreviations alone, turn off **Suggest common
phrases** in General or set `phrase_completion = false`.

**Rescue mixed English and Hebrew text**

Turn on **Settings > Shortcuts > Smart selection rescue**. Select a passage
such as `See akuo guko! שלום יקךךם` and double-tap Ctrl. You should get
`See שלום עולם! שלום hello`. Repeat while the result is still selected to
restore the entire original passage. Your configured double-tap key also
works here.

Smart rescue checks each word against both dictionaries. It preserves recognized
words, capitalized English, mixed-script tokens, saved exceptions, abbreviation
keys and backtick-delimited code. Two- and three-letter repairs require a
neighboring longer repair in the same direction. It keeps spacing and line
breaks, applies no spelling fixes or expansions, and never trains on the text.
If nothing qualifies, the editor receives no replacement.

Some key positions are ambiguous. For example, `tuvc,` can mean `אוהבת` or
`אוהב` followed by a comma. Smart rescue favors the ranked whole word
`אוהבת`. For unfamiliar names or a literal key-by-key conversion, turn the
option off and select one language at a time.

Holding Shift for capitals keeps automatic correction active without requesting
suggestions. Ctrl chords remain ordinary shortcuts.
**Settings > Shortcuts > Undo only** can additionally enable a single tap of
Left Ctrl or Right Ctrl. The configured double-tap action remains available unless disabled. Holding Ctrl or using
it in a chord never triggers the extra shortcut; the same cursor/focus safeguards
apply to both gestures.
Extra spaces preserve undo. Supported native controls also preserve undo across
a bounded typed suffix, as described above. Enter or cursor movement ends the undo
opportunity. Undo restores the original text and, when changed, the previous layout.
After an automatic spelling fix, you can also use Backspace to edit the word.
If you restore the original spelling in place before starting the next word,
ReCast keeps it for that occurrence. Fully erasing and retyping a word starts a
fresh check. If you use the undo shortcut after Space, you can request spelling
alternatives immediately, with your trailing spaces preserved.

Undo can pause automatic changes to the original word for this session.
Choose **Resume word** beside the undone correction to check it again.
This leaves saved exceptions intact. **Ignore word** saves a spelling exception
across restarts. **Allow again** removes that saved ignore rule. Legacy learned
exceptions remain editable in **Settings > Word rules**.
On macOS, an undo gesture completed while a correction is landing waits for that
correction to finish; later typing or cursor movement still cancels the queued undo.
macOS, Windows native Edit/RichEdit controls, and Linux AT-SPI editable controls
prefer verified replacement when supported, preserving surrounding text.
On macOS, controls with a verified selection can receive replacement text as
keyboard input. Native undo grouping and formatting depend on the host application.
Verified correction and undo preserve text typed while their worker is waiting
to edit. Typing that arrives after native confirmation also stays tracked while
ReCast records the correction. Undo uses the captured source layout to keep that text verbatim even
when restoring another keyboard layout. A tracked trailing Space lets the next
word correct normally without an extra warmup Space.
On macOS you can also Backspace over letters you just typed in the next word
while ReCast prepares an automatic fix in the same layout. ReCast checks the
edited text again. Deleting the separator cancels the pending fix.
During the destructive part of a macOS rewrite, keyboard events and mouse button
events wait briefly until the replacement is complete, then replay in their original
order. Continued typing stays tracked for the next correction and for undo.
Queued input that changes the cursor or makes the text unknown clears that context.

The macOS/Windows tray opens a native **Settings** window with General, Shortcuts,
Applications, and Word rules sections. General offers language preference,
spelling, completion, **Suggest common phrases**, **Fix merged words**, spelling sensitivity, and Start at login.
Sensitivity ranges from no automatic spelling edits to Conservative (one edit),
Balanced (two), and Flexible (three). Shorter words still have stricter limits.
The status submenu suggests Conservative
spelling if you undo at least five automatic spelling corrections and those undos
account for at least a third of this session’s spelling corrections. Layout-only
changes, abbreviation expansions, and completion choices don’t count.
The Linux control window offers language preference and live controls for
spelling, completion, merged words, and all four spelling sensitivity levels. The enabled
state survives restarts.

Settings uses visible General, Shortcuts, Applications, and Word rules navigation.
On smaller windows, settings scroll without shrinking controls. General includes
example previews using the current correction settings without typing, changing
the keyboard layout, or learning. Previews exclude prior words and application
restrictions. Choosing an example also selects its preview keyboard. You can override that layout. The result updates when
you change the example, layout, or correction settings. The tray exposes the
last detected application's mode and temporary pause directly below status.
Practice and **Settings > Shortcuts** offer a dedicated Ctrl for instant undo.
With the defaults, choosing **Use Right Ctrl for undo** assigns a single tap of
Right Ctrl to undo and keeps the double tap on Left Ctrl. Review the proposed
keys before enabling it. Shared keys keep the half-second wait for a double tap.

### Review a draft

Choose **Review draft…** from the macOS or Windows tray menu or the Linux
control window. Paste up to 64 KiB of plain text and choose **Review draft**,
or choose **Try example** with an empty field. English and Hebrew can share a
line. Live correction pauses while you edit in the active draft window.

1. Check the original and proposed wording. Every suggestion starts unchecked.
   The line and column refer to the original draft.
2. Check individual changes or use the layout, spelling and spacing buttons
   to select a whole category. Category selections, **Select all** and
   **Select none** apply across every page.
3. Choose **Locate** to highlight that occurrence in the result. It follows
   the replacement even when earlier changes have shifted the text.
4. Select and copy the result before closing. **Edit original** returns to
   the input and discards your selections. You can cancel a running review.

The reviewer uses the original passage for context. A checked suggestion
never changes how another word is evaluated. Layout checks use the same
evidence as selection rescue. Spelling and spacing use your current settings.
Saved exceptions and abbreviation keys are protected. The reviewer skips
links, mixed-script tokens, inline backtick code and fenced code. This is a
plain-text check, so review the proposed changes before using them.

ReCast keeps the draft in memory. It does not save it, send it to another
app, switch keyboards, or train personalization. Copying is manual.

### Command line

```bash
recast                 # Linux: background daemon; macOS/Windows: tray app
recast -f              # Linux: stay in the foreground
recast -g              # Terminal dashboard (Linux/Windows)
recast -w              # Control window (Linux only)
recast --stop          # Linux/macOS; on Windows, quit from the tray
recast --status        # Running state and configuration diagnostics
recast --review < draft.txt  # Preview spelling, layout and spacing changes
recast --find-phrases < sample.txt # Review recurring phrases without saving
recast --complete "keyb" --layout en # Preview the first page before Space
recast --complete "תודה" --layout he --after-space # Preview after Space
recast --complete "me" --layout en --context "let" --after-space
recast --explain "recieve" --layout en  # Preview a correction without typing
recast --explain "akuoguko" --layout en # Preview a layout change and a missing space
recast --explain=--quiet --layout en    # Preview text beginning with two hyphens
recast --explain "יקךךם" --layout he    # Preview visible Hebrew-layout text
recast --explain "baye" --layout en --context "data" # Preview with preceding text
printf '%s' 'See akuo guko!' | recast --rescue  # Prints See שלום עולם!
recast --write-config  # Create a commented config without overwriting one
recast --help          # All options and environment settings
```

The tray and Linux control window also offer **Pause in [application] until I
switch away** for the last detected external app. Switching to another identified
app ends this temporary pause automatically; **Resume in [application]** ends it
early. Unknown focus and ReCast's own controls preserve the pause. Saved app modes
remain unchanged and apply when correction resumes.

The Linux control window offers **Pause for 30 minutes** / **Resume** and
**Recent corrections**. Expand a correction to see its captured decision evidence,
then choose **Ignore this word** to save an exception. On macOS and Windows,
**Recent corrections…** opens a window with separate Original and Replacement
columns, timestamps, **Details**, and **Ignore word** where applicable. The first
entry’s details open automatically. The window shows a snapshot of up to 20
corrections, up to five per page depending on window height. Choose **Refresh** to include newer corrections; rows
stay stable while you inspect or ignore a word. Closing Settings, history, or
practice leaves ReCast running in the tray. Undone corrections remain visible and marked. Details
include both layout readings, dictionary/form matches, frequency ranks, and spelling
scores and competing candidates when spelling was evaluated. Evidence is captured
when the decision is made, stays in the bounded in-memory history, and is not
recomputed using later settings. Inspecting a correction does not add a word rule.

Use `--review` to check a draft from stdin. The report is tab-separated and
includes each original word, proposed replacement, location and category.
Keep the header and delete any rows you do not want. Leave the remaining
rows unchanged and in order.

```sh
recast --review < draft.txt > changes.tsv
# Review changes.tsv in a text editor, then run
recast --review-apply changes.tsv < draft.txt > revised.txt
```

Both commands accept up to 64 KiB of UTF-8 without NUL characters. Line
and column numbers start at 1 and count LF breaks and Unicode characters.
Byte offsets start at 0 and exclude the end. The apply command recomputes
suggestions and rejects invalid, duplicated or reordered rows before writing
any output. It checks retained rows only. Use the same original throughout.
Use separate file names because shell redirection truncates its destination.
The report contains text from your draft. Keep it private.

`--rescue` runs smart selection rescue offline, even when the desktop option
is off. It reads UTF-8 from standard input and writes the result to standard
output without adding a newline. Use `recast --rescue < draft.txt` to review
a file without changing it. Both input and result must fit in 64 KiB. Invalid
UTF-8, NUL characters or oversized text produce an error before any output.
Saved word rules apply. The command does not connect to the running listener,
capture keys, change layouts or save the passage.

Use `recast --rescue-preview < draft.txt` to review only proposed edits.
The tab-separated report has one row per change, or just the header when
nothing qualifies. Line and column start at 1 and count LF breaks and Unicode
scalars respectively. Byte ranges start at 0 and exclude the end offset.
All positions refer to the original input. For scripts, apply changes from
last to first to keep offsets valid. Evidence `word` means the word qualified
alone. A short word marked `neighbor` needed an adjacent longer correction
in the same direction. All rescue commands skip backtick and tilde fenced code.

To accept individual fixes, save the preview and delete unwanted rows in a
text editor. Keep the header, tabs and original row order.

```sh
recast --rescue-preview < draft.txt > review.tsv
# Edit review.tsv, then run
recast --rescue-apply review.tsv < draft.txt > corrected.txt
```

ReCast checks every retained row against fresh suggestions before writing
anything. Duplicate, reordered or mismatched rows fail the whole review.
Keep only the header to leave the draft unchanged. Checks cover retained
suggestions only, so use the same draft throughout. Keep the output path
separate from the input because shell redirection truncates the output file.

`--complete` shows the first page of choices for one visible word or prefix,
including the layout of each choice. Add `--after-space` to preview completion
for the finished word. Supply preceding words separately with `--context`.
This offline preview assumes Full correction mode and uses the supplied word
as written, even if an automatic correction would normally change it.
It does not capture keys, edit a document or train personalization.

`--explain` accepts one visible word with optional trailing punctuation and requires
an explicit `en` or `he` layout. It reports the replacement, planner operation,
layout evidence, spelling candidates, and protection or rejection reasons,
using this invocation's settings and saved lists. It never captures keys, changes
the OS layout, types text, or stops a running instance. Supply up to 16 preceding
visible words with `--context` to inspect a contextual decision. The supplied
words stay in memory for that invocation and never train personalization.
Punctuation and newlines end the supplied context just as they do while typing.
Without `--context`, the preview has no prior-word history. Live application
checks are unavailable; unsupported characters produce an error.
Use synthetic examples when sharing results. Shell history and process listings
can expose command-line arguments.

A capitalized word can be a name. ReCast skips merged-word repairs that
would discard a capitalized prefix based on just two or three remaining
letters. Automatic spelling still applies. Request spelling suggestions to
review alternatives.
Use **Ignore this word** to protect a particular spelling across restarts.

In the terminal dashboard, press **1** for status, **2** for corrections, or **3**
for shortcuts and help. Use Up and Down to select a correction or scroll help.
Home returns to the top. Press **u** on a paused word to resume it.
**e** or **Space** toggles correction, **p** pauses or resumes, **r** reloads
word lists, and **q** quits. Closing the control window or quitting the dashboard
ends ReCast. On macOS, use the menubar instead of the dashboard.

Starting ReCast normally replaces an existing instance. If a service manager would
immediately restart the old copy, ReCast explains how to stop that service first.
`--keep-others` bypasses replacement, but concurrent copies can correct text twice.
`--status` queries each running copy for its live settings, memory, listener health,
active application mode, and pause/disabled reason, including on Windows. An older
or unresponsive copy is reported as running with live status unavailable. If no
copy is running, it prints clearly labeled offline configuration diagnostics.
For a missed edit, look for **last automatic check** in the live report. This
shows the most recent recorded outcome across applications without the word.
A keyboard submission has no editor confirmation. If delivery is unconfirmed,
inspect the field before trying another edit. An earlier result can remain
visible when a shortcut, Enter or a disabled feature bypasses checking.
The report also lists the configured spelling and undo gestures. To avoid
accidental conversion, assign one Ctrl key to the double tap and the other
to single-tap undo in Settings.

## Configuration and files

| OS | Configuration directory |
| --- | --- |
| Linux | `~/.config/recast/` (or `$XDG_CONFIG_HOME/recast/`) |
| macOS | `~/Library/Application Support/recast/` |
| Windows | `%APPDATA%\recast\` |

Live UI settings save to `config.toml` and apply immediately. Changing spelling,
merged words, word or phrase completion, smart selection rescue, or language preference cancels
pending corrections and previews.
Manual edits to that file require a restart. If a pending edit conflicts with a change in the UI,
ReCast keeps the file intact and asks you to restart. Environment variables
override the file. Run `recast --write-config` for every supported
setting, including layout backends and injection timings.

The file accepts flat `key = value` lines and `#` comments, without tables or arrays.
Keys are environment names lowercased without `RECAST_`; for example,
`RECAST_SPELL_DIST=1` is `spell_dist = 1`.

```toml
# Example overrides; everything else uses its default.
prefer = "balanced" # balanced (default), english, or hebrew
spell_dist = 1      # Single-edit spelling fixes (default ceiling: 3)
complete = true    # Completion and abbreviations (default: true)
phrase_completion = true # Include common phrases in completion (default: true)
smart_selection = true # Rescue only likely wrong-layout words in selections (default: false)
split = true       # Restore spaces and check merged-word endings (default: true)
personal = false   # Persistent personalization (default: false)
```

**Fix merged words** is on by default in **Settings > General**. With automatic
spelling enabled, ReCast restores up to three missing spaces in common English
and Hebrew phrases. Try these examples in the live preview.

| Typed text | Result | Minimum sensitivity |
| --- | --- | --- |
| `goodmorning` | `good morning` | Conservative |
| `תודהרבה` | `תודה רבה` | Conservative |
| `howareyou` | `how are you` | Balanced |
| `forthefirsttime` | `for the first time` | Flexible |
| `akuoguko` on the English keyboard | `שלום עולם` | Conservative |

Each inserted space counts as one spelling edit. Every letter must match a
phrase in ReCast’s bundled data. Changing keyboards as part of the same edit
requires a reviewed phrase. Capitalization and punctuation carry over, so
`Goodmorning!` becomes `Good morning!`. Undo restores the original text and
keyboard layout.

Recognized words and ambiguous forms can stay joined. Tap **Left Shift** to
review alternatives such as `this is` for `thisis` or `שבת שלום` for `שבתשלום`.
You can still request spacing suggestions in the current language with automatic
spelling or **Fix merged words** off.

When no phrase matches, ReCast can also recognize a common prefix of at least
three letters and **replace the entire merged token with its corrected final word**.
For example, `hellorecieve` becomes `receive`, and `helloakuo` becomes `שלום`.
Trailing punctuation and the final word's capitalization are preserved. Undo
restores the entire original token. Turn off **Fix merged words**, set
`split = false`, or use `RECAST_SPLIT=0` to disable both automatic behaviors.
For capitalized tokens, ReCast avoids discarding the prefix if the remaining
text would need both a layout switch and a spelling change. It can still
switch an exact match. Some plausible names also block automatic spelling
and suffix replacement. Use explicit suggestions to review alternatives.

Spelling defaults to words of at least 4 characters and suggestions ranked within
75,000 for English words of at least eight letters (normally 20,000 for shorter words).
Before a costly short-word edit or a repair that would lose a final `s`,
ReCast can check adjacent letter swaps up to the configured rank limit.
Some listed words without their own rank can use evidence from ranked
relatives, including English compounds and Hebrew feminine plurals.
Cheap two-edit repairs can use the full rank limit from eight letters; more
speculative two-edit repairs of long words are limited to rank 15,000. Completion
defaults to prefixes of at least 2 characters and rank 100,000.
Short layout switches accept ranks up to 30,000, or 50,000 after at least two
confirmed words in the target language; `short = false` restricts them
to ranks up to 500. When both layouts produce recognized words, the alternate
reading must rank within 500 for up to four letters or 5,000 for longer words
and have a tenfold frequency advantage over a ranked original. After two
confirmed words in the target language, the limits relax to rank 20,000
and a twofold advantage. `freq = false` disables this tie-break.
An unchanged word recognized in both layouts can inform phrase suggestions
without confirming either language. Reopening a word with Backspace or undoing
a correction resets the count of confirmed words.

Choose **Balanced**, **Prefer English**, or **Prefer Hebrew** from **Language
preference** in the tray/menubar, **Settings > General**, or the Linux window.
In the terminal dashboard (`recast -g`), press **b** to cycle through these modes.
Changes save and apply immediately. For a command-line launch, use
`RECAST_PREFER=english recast` (or `hebrew` / `balanced`); services use
`prefer = "english"` in `config.toml` after a restart. `recast --status` shows
the active preference; `--explain` includes its decision checks.

**Balanced** retains the existing symmetric rules. A preference adds checks only
to automatic switches into the other language: exact targets of 2–3 letters must
rank within 500, longer targets within 5,000. A recognized preferred-language
word stays unchanged without an established run in the other language. After two
confirmed words in that language, the limits relax to 5,000 and 20,000 respectively.
Combined layout and spelling repairs require at least five target letters and
rank within 5,000 (20,000 with an established run). Supported Hebrew prefixes can
use their ranked dictionary stem. Unranked targets are left unchanged.
These conservative heuristics trade some automatic corrections for fewer unwanted
switches; they are not measured confidence probabilities. Switching toward the
preferred language retains all Balanced protections. Explicit conversion,
completion, abbreviations, and spelling within the current language work as usual.
Automatic learned layout replacements also pass the preference checks.

An absent config uses defaults. Invalid values produce diagnostics and fall back;
an unreadable config stops startup so exclusions are not silently discarded.
If ReCast cannot read an existing `state.txt`, it starts with correction off.
Enable correction explicitly or fix the file and restart. A missing `state.txt`
uses the first-run default of enabled.

| File | Purpose |
| --- | --- |
| `config.toml` | Settings; optional until created or saved from the UI |
| `abbrev.txt` | Custom `abbr = expansion` rules; `#` comments allowed |
| `phrases.txt` | Personal English and Hebrew phrases for explicit completion |
| `ignore.txt` | Words to leave alone, one per line; `#` comments allowed |
| `learned.txt` | Legacy saved exceptions; no longer populated by undo |
| `state.txt` | Saved enabled/disabled state |
| `welcomed` | Marker for the one-time correction hint |
| `setup-complete` | macOS setup marker; missing requirements still reopen setup |
| `personal/` | Opt-in personalization files, `rules.txt` rule counts, `abstains.txt` aggregate near-miss counts, and `usefulness.txt` usage counts |

ReCast watches `abbrev.txt`, `phrases.txt`, `ignore.txt`, and `learned.txt` for changes on
macOS and Linux. Windows and the fallback watcher check every two seconds.
Settings, word lists and personal data have an 8 MiB limit per file.
ReCast rejects oversized files without reading a partial set of rules.

**Settings > General > Advanced settings** opens the config file in your editor,
creating it if needed without overwriting existing content. **Settings > Word
rules** opens the native editors for ignored words, learned exceptions,
abbreviations, and personal phrases. **Reload lists** reports any files ReCast couldn't read. Those
lists keep their last loaded rules. Other lists still update, and deleting a file
clears its rules.

### Personal phrases

Open **Settings > Word rules > Personal phrases** or edit `phrases.txt`.
Put your most useful phrases first. For example,

```text
# Team greetings
good morning team
good morning everyone
יום הולדת נפלא
Zyquora release notes
```

Save, type `Good`, press Space, then tap **Right Shift**. The first choice
is `Good morning team`. Try `Zyq` before Space to find a project name even
when the dictionary doesn't know it. Personal phrases can match from three
letters of the first word, subject to your completion minimum. In Full mode
they also work from the middle of a phrase, such as `יום הו`.

Use up to 1,024 unique phrases, each with at least two words and at most 64
characters. Use English letters or Hebrew letters per line with single spaces.
Blank lines and lines starting with `#` are ignored. ReCast keeps the letters
you typed and copies the remaining capitalization from your phrase.

Longer matching context wins. Personal entries come before bundled entries
for the same context. Abbreviations still take priority. Turning off **Suggest
common phrases** hides both lists. Personal phrases stay in a local plain text
file and appear only when you request completion. Avoid storing secrets.

**Use initials.** For any saved phrase of three or more words, type the first
letter of each word and tap **Right Shift** before Space. Try `gmt` for
`good morning team`, `ZRN` for `Zyquora release notes` or `יהנ` for
`יום הולדת נפלא`. A word suggestion may appear first. Tap again to cycle
through matching phrases in list order. Initials preserve the saved spelling
and capitalization. They never trigger automatic expansion. An abbreviation
for the same letters takes priority.

### Find phrases in a writing sample

1. Open **Settings > Word rules > Personal phrases > Find phrases…**.
2. Paste a sample of your own writing and choose **Analyze**. ReCast uses
   only this sample. It does not collect text from your typing history.
3. Review the counts and initials. Delete unwanted lines and edit the rest.
   **Back to list** discards the sample or review and restores your draft.
4. Choose **Add to list**. Check the combined list, reorder it if needed,
   then choose **Save**. Only this last step writes the file.

For example, paste these two lines into **Find phrases**.

```text
Weekly Project Update. The draft is ready.
Weekly Project Update. The review is complete.
```

ReCast suggests `Weekly Project Update` with two occurrences. After saving,
type `wpu` and tap **Right Shift** to try it. Undo restores `wpu`.

The finder accepts up to 64 KiB of UTF-8. It ranks up to 20 phrases by
frequency and length, requires two separate occurrences, and groups English
capitalization variants under the first spelling. Candidates contain 2–12
words and 7–64 characters. Line breaks, punctuation, changes of script and
code spans break matches. The finder skips bundled phrases and, in the
editor, phrases already in your draft. Review results for sensitive text.

For a standalone report, run `recast --find-phrases < sample.txt`. The command
reads only stdin and the built-in phrase list. It writes suggestions to stdout
with counts and initials on comment lines. An empty result means nothing
qualified. Paste selected lines into **Personal phrases** to keep them.

### Abbreviations

For abbreviations, add rules to `abbrev.txt`:

```text
btw = by the way
addr = 1 Main Street, Tel Aviv
תז = תזכורת
```

Rules expand in the active English or Hebrew layout when you finish the word,
and take priority over automatic corrections.
Use a single word or punctuation sequence as the shortcut. Keys may contain
punctuation, such as `c++`. Use a tab as the separator if the key contains
`=`. Expansions must fit on one line and may contain literal tabs. The editor
flags invalid rules by line number. Reloading a hand-edited file skips invalid
rules and keeps valid ones. The longest matching rule wins, and additional
sentence punctuation is preserved.
Right Shift also offers an expansion. Capitalization follows your input:
`Btw` becomes `By the way`. No abbreviations ship enabled; `complete = false`
disables both abbreviations and word completion.

The separate spelling-suggestion gesture (Left Shift by default) requests
alternatives in the current language, including short misspellings (`hte` → `the`)
and valid English words (`form` / `from`). It works with automatic spelling and
completion disabled. When the current reading is weak and ReCast recognizes
a whole word in the other layout, that repair can come first. For example,
type `thbyrbhy` on the English keyboard and tap **Left Shift** to try **אינטרנט**.
Tap again for other candidates, including local spellings. On macOS the text and
layout change only when you accept. Enter cancels. Windows and Linux cycle
directly. Undo restores the original word, layout, and tracked spaces.
Requests preserve capitalization and trailing punctuation. Choices use pages of
four, with the original text between pages; keep tapping to reach later alternatives.
Explicit correction includes dictionary words absent from the frequency corpus
and supports tracked words up to 64 characters. Choosing an alternative to a valid dictionary word does not train
an automatic replacement for that word.

Word completion uses the active English or Hebrew layout. Two-letter prefixes
use exact matches. Longer prefixes can recover a missing, extra, wrong, or swapped
letter; prefixes of 6–20 characters can recover two such errors when their first
two letters are intact. Cycling and undo always restore your original prefix. Prefix
length limits count characters in either language. English apostrophe prefixes
such as `don'` can complete to `don't`; saved apostrophe words are also candidates.
Saved words in `ignore.txt` and persistent undo exceptions are also completion candidates, including names
and technical terms absent from the bundled dictionary. Saved identifiers remain
completable after digits or punctuation, such as `sha2`, `my_`, and `node.`.
Completion presents four choices, then restores the original prefix. Keep tapping
to reach the next page instead of repeating the same four choices forever. After
the final page, the sequence starts again. Undo always restores the original prefix.
Bundled technical vocabulary is available even without a general-language frequency
rank. Later pages include every exact dictionary match within the tracked word
length limit, even from short prefixes and without a frequency rank. Edited
prefixes retain their confidence limits.
Opening quotes, brackets, and trailing sentence punctuation are preserved around
corrections and completions. Hebrew dictionary lookup accepts both ASCII quotes
and Hebrew geresh/gershayim; quoted completion preserves the typed quote style.
Completion and spelling suggestions also work on the last finished word while
the cursor remains after its tracked spaces. Every choice and undo preserves
those spaces; typing the next word accepts the choice without requiring another
Space. Hebrew completion can attach supported prefixes to ranked dictionary
stems or saved words even when the combined form has no separate dictionary entry.
Choosing original text in either suggestion cycle keeps that occurrence unchanged
on Space. It does not save an ignored word; later occurrences remain eligible for
automatic correction.

### Application exclusions

On macOS and Windows, open **Settings > Applications** and choose the last detected
app or a saved app. **Use last application** refreshes that list after switching
apps. On Linux, use **Application modes** in the control window:

- **Full correction** follows the global spelling/completion settings.
- **Layout only** keeps layout correction and undo, with spelling, abbreviations,
  completion, and personalization disabled in that app.
- **Manual only** disables automatic rewrites and personalization while retaining explicit conversion, spelling suggestions, completion, and undo. Useful for terminals and code editors.
- **Off** excludes the app from processing.

Choose a saved application and set its mode to **Full correction** to restore it. Changes save together and apply
immediately. Changing an application mode clears the current typing context,
including queued edits and pending learning.
You can also edit these values and restart:

```toml
# Exact IDs, comma-separated and case-insensitive; no wildcards.
exclude_apps = "Alacritty, org.keepassxc.KeePassXC"
layout_only_apps = "code, org.gnome.TextEditor"
manual_only_apps = "Alacritty" # explicit gestures only
undo_shortcut = "right_ctrl" # optional single-tap undo; none (default), left_ctrl, right_ctrl
# Shortcut defaults; these settings are global, not per-application.
action_shortcut = "ctrl" # ctrl, left_ctrl, right_ctrl, left_shift, right_shift, none
completion_shortcut = "right_shift" # left_ctrl, right_ctrl, left_shift, right_shift, none
correction_shortcut = "left_shift" # explicit spelling alternatives; same choices, separate key
# macOS uses bundle IDs; Windows uses executable filenames including .exe.
```

At startup, action and undo bindings take priority, followed by completion.
If the default spelling shortcut (Left Shift) is taken, spelling suggestions
use Right Shift when it is free. An explicitly configured shortcut that
conflicts is disabled and reported in diagnostics. Abbreviation expansion is
unaffected.

Excluded apps receive no corrections, expansions, completion, undo rewrites,
word logging, or learning. Global events still track key releases. Off takes
precedence over Manual only, then Layout only, if an app appears in multiple lists. With any application restrictions
configured, an unknown active application also suspends processing.
On **native GNOME/KDE Wayland**, correction requires the AT-SPI helper
and an accessible focused control. Application rules use the executable basename
there; Hyprland, Sway, and X11 retain their existing application identifiers.
After returning to an allowed app, finish the current word with Space/Enter to resume.

The compact tray menu contains Status, Pause, Review draft, Recent corrections, Language preference,
Settings, Help, and Quit. Status includes the current application mode, recovery details, and
correction counts. **Pause correction** groups temporary pauses and **Disable until
I enable it again**, which persists across restarts. The icon distinguishes active,
paused, disabled, and attention states by shape. macOS uses a monochrome template
icon that adapts to the menubar appearance. The Linux window uses the same status
wording and groups pause controls.

The status submenu and Linux window explain Active, Disabled, Paused,
Excluded application, Secure Input, unavailable keyboard capture, and unknown
application identity, with a suggested recovery action. Routine corrections stay
silent. `--status` exposes the same status from the running process.

### Word-rule editor

Open **Settings** in the tray/menubar and select the **Word rules** section, or
expand **Settings > Word rules** in the Linux control window.
Choose **Ignored words**, **Learned exceptions**, **Abbreviations**, or
[**Personal phrases**](#personal-phrases). Enter one word or phrase per line.
Write abbreviations as `shortcut = expansion`.
Learned exceptions shows legacy saved exceptions; new undos never add entries. Single-undo
session exceptions are not listed. Other lists still apply when you remove a word.

**Save** applies changes immediately. **Cancel** leaves the rules unchanged.
Correction pauses while the editor is open and returns to its previous enabled
or paused state when you close it. Invalid entries and failed saves keep your
edits open. If rules changed on disk while you were editing, copy your edits and
reopen the editor before saving, so newer changes are not overwritten.

## Privacy

ReCast processes global keyboard events locally. It uses no telemetry, remote
dictionaries, or update checks. Recent corrections and new undo exceptions stay
in memory. Explicitly ignored words are saved locally. Saving aggregate undo counts
requires `rule_stats = true`. Debug logging and personalization are off by default.
Synthetic input replaces text without using the clipboard.

Open **Help > Start live log…** in the tray or choose **Live log…** and then
**Start new log** on Linux. Logging only starts on request. It shows timestamps,
correction and undo text, and Accessibility, listener, or keyboard setup issues
as they appear.
Choose **Stop logging** in the window to review the entries. **Start new log**
clears them and starts recording again. Closing the window stops and clears
the log. Up to 500 lines stay in memory. Leave logging off when typing sensitive text.

Live status uses an authenticated connection on localhost only. Its random access
token is stored under the user's cache directory (owner-only on Unix); status
responses contain configuration and application identity, never typed words or
recent corrections. Nothing is sent to a remote service.

On macOS, ReCast suspends processing while the OS reports **Secure Input**.
ReCast also skips protected native Windows edit controls and blocks capture at
focus checks when Linux AT-SPI reports a password field. AT-SPI may be missing,
busy or unable to identify a field. For browsers and custom controls
that do not expose these protections, add the application to the Off list.

`RECAST_DEBUG=1` prints a text-free trace of automatic search and delivery to
standard output. A process-local ID links search, validation, delivery and
commit or cancellation. Search reports the layout, proposed language, presence
of phrase context and selected rule or abstention gate. Search and validation
times count from the start of the search. Delivery time starts at validation.
Check the commit event for undo eligibility. An editor can acknowledge a write
before ReCast detects that focus changed. A score
lead is a policy margin, not a probability. The trace omits keys, words,
candidate strings, application names and document identities. Leave it off
when timing or language information is sensitive. A slow reader can miss
events. Use `--explain` with a synthetic example to inspect candidate text.
Set `rule_stats = true` in `config.toml` (or `RECAST_RULE_STATS=1`) to save
automatic correction and undo counts in `personal/rules.txt`. Rows cover layout,
missing-space split, spelling or learned replacement, abbreviation, and combined
layout plus spelling. They contain no typed words, application names, or key
timings. Manual conversions and completion taps are excluded. Counts update on
successful text replacements and flush about every 30 seconds. This setting is
independent of personalization and is off by default.

The same setting saves aggregate abstention counts in `personal/abstains.txt`:
which gate rejected a near-miss automatic decision, plus how many came within one
unit of the shared acceptance threshold. These counters contain no typed words,
application names, or key timings, flush about every 30 seconds, and appear in
`recast --status`. They help tune recall gates from undo and ambiguity reports;
ReCast does not automatically retune ranking from them. `--clear-personal-data`
removes them.

The same setting saves aggregate usefulness counters in `personal/usefulness.txt`:
completion sessions, extra cycling taps, accepted choices, first-choice acceptance,
abandoned offers, automatic corrections, and correction undos. One session begins
with a successfully inserted offer; acceptance requires finishing the chosen word.
Returning to the original prefix, continuing to edit, undo, or losing context ends
an offer as abandoned. Unresolved offers are not counted as accepted or abandoned.
These counters contain no words or application IDs, flush about every 30 seconds,
and appear in `recast --status`. The counts support acceptance and undo ratios;
they do not automatically retune ranking. `--clear-personal-data` removes them.

ReCast also saves pending changes to enabled statistics and personalization
files when you quit from the tray, close the Linux control window, exit the
terminal dashboard, or use `recast --stop` on Linux or macOS. A forced shutdown
can still lose changes since the last save.

`RECAST_PERSONAL=1` saves word/correction data and aggregate key timings under
`personal/`. With this option enabled ReCast checks focus before sampling
each press and release, which can add latency on slow desktops. On Linux and
in Windows controls without supported password-field
detection, the word data can include sensitive text. Personal files are user-only
on Unix. Pausing or disabling correction stops tracking words and timing samples.
It also cancels queued corrections and discards pending learning, even if you
resume before pressing another key.

Frequency and correction-pair learning skip tokens with slashes, `@`, `=`,
embedded whitespace, control characters or hidden direction markers. They also
skip tokens starting with `#` or `www.` even inside ASCII quotes or brackets,
tokens without letters, and words longer than 64 characters before or after
lowercasing. ReCast skips matching rows on load. They can disappear on the
next save. This filter cannot identify all secrets. It does not erase existing
files, history or exports.

After eight eligible press intervals, ReCast also uses recent typing speed
to space out speculative English searches. The minimum gap ranges from 2 to
20 milliseconds. This running estimate stays in memory and changes only
when preparation can run. It cannot authorize an edit.

Automatic corrections train word frequency and replacement
pairs only after subsequent typing retains the result; undo, deletion, and detected
focus changes cancel pending learning. Completion offers do not train replacement
pairs merely by being displayed: only a retained choice, finished with Space or
Enter, can train word frequency or a manual spelling repair.
When ReCast misses an English or Hebrew typo, use Backspace to fix it, then
press Space. With personalization enabled, ReCast learns the word even when
it has surrounding brackets or trailing sentence punctuation. Each repair
contributes one vote when the original is unrecognized and the replacement is
a ranked dictionary word within the edit limit. At least two votes are required
for an automatic learned replacement.
Completion ranks exact and edited prefix matches together, penalizing each edit
tenfold (a hundredfold for two-error recovery) and accounting for the taps needed
to reach each choice. Frequency and context
lead; saved keystrokes add at most a 60% ranking benefit, so long words cannot
dominate merely by having a long suffix. One-letter completions retain their
frequency weight. Otherwise equal capped scores prefer the shorter word.
For three-letter prefixes,
typo recovery runs only when no exact offer exists. Configured abbreviations still
come first. Retained word frequency influences ranking when personalization is on.

Completion and manually requested spelling offers use bundled English and
Hebrew phrase priors immediately, even with personalization off. Curated weights
are supplemented by 994 measured pairs from two public Leipzig news samples
([source and attribution](licenses/leipzig.txt)),
each containing 10,000 sentences. Measured pairs require at least five occurrences,
conditional frequency of 5%, and association of at least three times the independent
word-frequency expectation. Weights remain bounded to four; counts and pinned source
checksums are in `src/phrase_counts.tsv`. Explicit completion and manual spelling
offers also use 560 additional English pairs from `src/intent_counts.tsv`, with
the same evidence thresholds and raw dictionary/top-20,000 frequency trust.
For example, `for` after `task` ranks `force` ahead of `forget`. Eligible weights
are prepared at build time and cached for the previous finished word; overlapping
phrase sources use their maximum weight.

Missing-space correction uses a separate index built from `src/intent_counts.tsv`,
`src/phrases.tsv`, and [reviewed phrases](src/dictionary/spacing.txt). Measured
phrases need a unique segmentation, at least six letters, common component
words, and at least five occurrences. Automatic correction requires at least
15 occurrences for two words or eight for longer phrases. Measured phrases
that resemble a common word stay in manual suggestions. The
[spacing tests](src/dictionary/spacing.rs) replay every indexed form through
the offline preview.

Automatic spelling and explicit suggestions also recognize common English and
Hebrew requests. For example, `send me the lnik` can become `send me the link`
and `שלחתי לך קישיר` can become `שלחתי לך קישור`. For supported requests,
ReCast considers verb forms, recipients, modifiers and singular or plural
wording. The same typo `fiels` can resolve to `files` after `send me those`
or `field` after `fill in this`. These cues rank eligible words without
relaxing short-word or layout safeguards.

When the statistical model is neutral, a nearby word in the same language
can break a close tie. Repeating a two- or three-word phrase favors its
previous continuation over a more recent mention. If the longest matching
examples disagree, ReCast skips this history bonus. The bonus excludes the
250 most frequent words in each language and ignores immediate repetition.
It uses the existing in-memory history. No additional text is saved.

Personalization additionally boosts pairs retained at least
twice in the current typing context; these pair counts remain in memory. Focus changes, cursor
moves, deletion, undo, and Enter clear phrase context; punctuation ends the
previous-word link. Disabling personalization discards learned pair counts while
keeping the public phrase priors available.

The same context retains at most 16 visible words in memory and supplements the
one-word priors with a local, smoothed 4-gram model. It scores a candidate against
up to three preceding words, backing off when longer contexts are sparse. The
interpolation returns counts lost to pruning or phrase boundaries to the shorter
context. A history with no retained continuations contributes no new evidence.
Longer-context likelihood is compared with the previous-word distribution, so it
adds evidence without counting the one-word phrase prior twice. This preserves
useful phrase evidence when extra history is sparse: `baye` after `the data` or
`we store all the data` can still resolve to `base`, as it does after `data`.
The model contains 59,644 measured 1-to-4-grams from the same pinned public news
samples, stored in about 1.2 MB of read-only executable data. Context counts
must occur at least four times before influencing ranking. Relative likelihood
adjustments are bounded; mixed-script transitions do not borrow evidence from
the other language. Neither context nor the model requires a network service.

Tap the completion shortcut (Right Shift by default) before Space to request an
English or Hebrew spelling suggestion when the prefix has no exact completion. Repeated taps
cycle alternatives and return to the original text. Phrase context ranks these
manual offers; automatic spelling retains its confidence gates. Existing words
are not reconsidered by the manual spelling list. Explicit abbreviations retain
priority. Finishing a selected spelling repair of the same or shorter length can
train its correction pair when personalization is enabled; unaccepted offers and
longer prefix completions do not.

Same-layout automatic English spelling applies context to every eligible candidate
before deciding, allowing sentence evidence to reconsider a previously confident guess.
Ordinary context adjusts cost by at most eight units in either direction.
A recognized English or Hebrew continuation gets a 32-point discount instead.
For example, after `we booked a`, `fliht` favors `flight` over `flint`.
Typing `flint` itself leaves the word intact.
The winner must still lead both keeping the original and the next candidate by
at least four units. Context never widens edit-distance or frequency limits.
Word protection, ALL CAPS, ignored words, and undo exceptions still apply. This
also supports a combined layout and spelling repair, with independently accepted
alternate-layout matches taking precedence over contextual intent. Recent correction
details include the phrase weight and cost adjustment.

Hebrew spelling corrections and manual offers search one letter insertion, deletion,
substitution, or transposition, favor missing/extra ו and י, enforce final-letter
positions, and recognize the layout planner's supported prefix stacks. Candidates
need a ranked dictionary word or stem. Existing words and saved exceptions are
preserved; the spelling enable, minimum-length, and rank settings still apply.
Balanced and Flexible spelling also recover two cheap edits in plain stems with
at least six letters, preserving the first two stem letters. The total edit cost
cannot exceed 180, and the target rank cannot exceed half the configured limit
or 10,000, whichever is smaller. Supported prefixes do not count toward that
minimum stem length. For example, `אינטררנטט` becomes `אינטרנט` and `מעכרותת`
becomes `מערכות`. Conservative spelling keeps one-edit search; explicit correction
requests can offer these long-stem repairs regardless of automatic settings.
Automatic Hebrew corrections require at least four letters and a 20-point lead
over both the next candidate and keeping the original. Hebrew uses the same
context limits as English. Neighboring physical keys and repeated
letters receive lower costs. A stray key after an otherwise exact word of at
least four letters also receives a lower one-edit cost. These cheap repairs use
the configured spelling rank ceiling; speculative single edits retain a ceiling
of 30,000. Inferred prefixes receive
a score surcharge rather than inheriting the stem's full confidence. Correction
details show candidates, costs, frequency rejections, prefix evidence, learned
discounts, and the keep-original comparison.
Manual spelling search normalizes niqqud and Hebrew
or ASCII quotes for lookup, preserving them attached to their original letters
in offered repairs. A decorated letter cannot be deleted. Automatic Hebrew spelling
accepts plain letters only. Live keyboard capture
still supports the existing unshifted Hebrew keymap; this does not add niqqud input
capture or new Linux injection mappings.
Ambiguous candidates remain available through the completion gesture. Hebrew
repairs preserve the current layout and punctuation, replace only the changed
suffix, and support the same undo and retained-correction learning as English.

Before a combined layout and spelling repair, both language assessments compete
under their existing confidence gates. A candidate rejected by its own confidence
gate can still veto an ambiguous switch.
Reading source letter keys as alternate-language punctuation adds uncertainty;
English punctuation is preserved when evaluating a Hebrew repair. Exact layout
decisions retain their existing word, frequency, and history guards. Exact matches
and alternate-layout typo repairs that pass these checks without context take
precedence over contextual intent and learned replacements. For unresolved
alternatives, a supported phrase in the preceding word's language can resolve the
language choice without bypassing either speller's acceptance gates. Scores are
heuristics, not confidence percentages.

The completion gesture checks both layouts. Current-language exact matches,
known words, and explicit abbreviations retain priority; exact alternate-layout
matches remain reachable on later pages. An exact alternate-layout prefix match
can precede weak current-layout offers. Acceptance
by the completion tap switches layout and inserts the completion together. Cycling
back or undo restores the original text and requests the original layout. A refused
initial layout switch cancels insertion. No automatic layout change happens from
these completion suggestions before the gesture.

With personalization enabled, repeatedly retained English and Hebrew correction pairs also
adjust the ranking cost of transpositions, neighboring-key substitutions, and
missing letters (including extra letters in Hebrew). Each language trains its own
counts. The discount is capped at 15 score units, does not widen edit-distance or frequency
limits. A retained automatic correction contributes one vote; an explicitly
selected and retained spelling repair contributes three. Merely displaying an
offer contributes nothing. Undo withdraws three votes, saturating at zero,
weakening the rejected pair and its learned edit-class evidence. Ordinary word
frequency still counts each retained word once.

In Full correction mode, learned exact layout pairs can switch in either direction
even when automatic spelling is off. Layout only and Manual only neither consult
nor update personal vocabulary and correction pairs. Explicitly configured word
rules remain available for manual suggestions.
Accepted exact alternate-layout matches and independently confident
alternate-layout typo repairs are chosen before learned pairs are considered.
Otherwise, learned pairs compete with independently inferred actions and preserving
the original token. Configured
abbreviations take precedence, unknown
layouts remain untouched, and single-letter inputs never trigger learned repairs.
Repeated Hebrew spelling pairs stay in Hebrew. Learning requires `personal = true`.

Learned replacements require at least two retained votes, twice the votes for all
competing replacements combined, and a lead of at least two votes. Ties and weak
leads do not trigger a learned replacement. Correction-pair votes halve every
30 days, including their contribution to learned typo costs. New observations do
not reset the aging period. The local `personal/confusions.txt` file stores the
decay timestamp in a fourth column; existing three-column files remain readable
and start aging when first loaded by this version.

Before the contextual intent comparison, ReCast accepts exact alternate-layout
matches and alternate-layout spelling repairs that independently pass its existing
tolerance and bilingual confidence checks. Context cannot veto or change these
accepted matches. Source-word, frequency, edit, language-preference, and focus
protections remain in force. Remaining eligible layout, spelling, and learned
actions share one intent comparison with keeping the original. Equivalent visible
actions are deduplicated. Spelling retains its minimum margin over both the original and
same-language or other-language alternatives, normalized against each model's
acceptance threshold. Learned evidence uses its decayed support advantage;
layout eligibility retains its frequency and recent-language checks.
Conflicting actions or a lead below four policy-cost units leave
the text unchanged. Existing pipeline eligibility and language-preference gates
still apply. These scores are heuristics, not calibrated confidence percentages.
Completion remains an explicit shortcut action and uses the same contextual
evidence for ranking; it is never inserted automatically while typing a prefix.

With personalization enabled, words retained at least twice also become completion
candidates even when absent from the bundled dictionary.

To inspect saved personal data, choose a new directory under a private parent.
Quit ReCast first for a consistent copy that includes pending changes.

```bash
recast --export-personal-data NEW_DIRECTORY
```

This exports any saved vocabulary, correction pairs, timing profile and rule,
abstention and usefulness counts as text. It skips temporary snapshots and
unrelated files. It creates no directory if there is nothing to export and
never overwrites an existing directory. Unix permissions are owner-only.
On Windows, choose a parent directory with appropriate inherited permissions.
ReCast writes a temporary folder beside the requested destination and renames
it only after saving every file. A forced quit can leave a hidden
`.recast-export-*` folder there. **Exports can contain sensitive text.** Use a
private parent folder and remove unwanted copies, including leftover temporary
folders, when no export is running.

To clear ReCast's own files,
**stop ReCast first**, then run:

```bash
recast --clear-personal-data
```

This removes ReCast's personalization and rule-statistics files. Your ignored
words and saved exceptions remain intact. If ReCast cannot check for running
copies, it leaves the data in place and reports the error.

If ReCast cannot read a saved vocabulary, correction, or statistics file at
startup, it skips saving that file for the rest of the session. Fix the file's
permissions or UTF-8 encoding and restart ReCast to load it again.

## Troubleshooting

- **No corrections:** check the enabled state, installed keyboards, permissions,
  exclusions, and `recast --status`. On Linux, verify `input` membership and `uinput`
  access, then inspect the service journal.
- **Wrong Linux backend:** set `layout_backend = "hyprland"` (or `sway`, `kde`,
  `gnome`, `x11`) and restart. Hyprland needs the current
  `HYPRLAND_INSTANCE_SIGNATURE` and `XDG_RUNTIME_DIR` in the process environment.
- **macOS permissions broken after reinstall:** remove the old Accessibility entry
  and add the running copy shown in setup. `make app` resets privacy grants;
  for a manual reinstall, `tccutil reset All com.recast.app` resets them before you
  grant access again. Relaunch afterward if needed.
- **Unwanted spelling fixes:** undo the correction, ignore the word, enable
  Conservative spelling, or disable spelling in Settings.

## Development

For quick feedback while editing, run `cargo check --locked` or a focused unit
test such as `cargo test --locked --bin recast phrase_memory_and_weights_are_bounded`.
On macOS and Linux, `make test` compiles the tests once and runs the unit and
integration suites in parallel. Use `cargo test --locked` on any platform to
run the same suites in sequence.

Cargo caches the embedded dictionaries and language model separately so editing
application code can reuse them. Development and test builds keep file and line
numbers in backtraces. For full debugger support, set
`CARGO_PROFILE_DEV_DEBUG=2` for builds or `CARGO_PROFILE_TEST_DEBUG=2` for tests.

For local releases, `cargo build --locked --release` keeps optimization level 3
and reuses compiled code across edits. Keep the `target` directory between builds.
The Binaries workflow uses fat link-time optimization and a single codegen unit
for smaller downloads. To build with those settings in a separate cache, run

```sh
CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
    cargo build --locked --release --target-dir target/distribution
```

`cargo test independent_correction_evaluation -- --nocapture` reports unwanted
changes, missed fixes, wrong fixes, precision, and recall on independently authored
evaluation cases in `tests/data/evaluation.tsv`. Standalone cases were frozen before
the Hebrew and phrase changes, with exact baselines for existing failures. Expected
results still count toward accuracy; a passing baseline test does not imply perfect
correction. These synthetic cases are not a random sample of real user typing and
must not be used to tune thresholds. The original regression corpus remains separate.
Reviewed baseline changes are recorded separately in
`tests/data/evaluation_updates.tsv`, leaving the frozen examples unchanged. Each
update must name the exact old and new result and a review reason; stale updates,
new errors, and unreviewed changes fail the test. Replacing a wrong correction
with abstention is allowed only as an explicit update and still counts as a miss.

Regenerate the measured phrase priors by downloading the two public archives named
in `src/phrase_counts.tsv`, then running:

```bash
python3 scripts/build_phrases.py /path/to/eng_news_2020_10K.tar.gz /path/to/heb_news_2020_10K.tar.gz
python3 scripts/build_intent.py /path/to/eng_news_2020_10K.tar.gz /path/to/heb_news_2020_10K.tar.gz
python3 -m unittest discover -s scripts -p 'test_*.py'
```

The builder verifies pinned SHA256 checksums, respects sentence and punctuation
boundaries, and keeps at most 512 pairs per language. Add `--check` to verify the
committed output without changing it. Only aggregate phrase counts are bundled;
the app never downloads corpora or sends typed text to a server. The intent
builder retains counts observed at least twice, including true context totals
before pruning, and never trains from the correction evaluation cases. It also
supports `--check`. Compare contextual and context-free latency with:

```bash
cargo test --release benchmark_intent_latency_distribution -- --ignored --nocapture
```

```bash
cargo build --locked --release
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --release
cargo test correction_accuracy_corpus -- --nocapture
make bench
```

See [PERFORMANCE.md](PERFORMANCE.md) for search optimizations and benchmark
scope, the [backend audit](BACKEND-AUDIT.md) for paired measurements, and
[0.11.0 verification](DISTRIBUTION.md#0110-candidate-verification) for current results.
See [cross-platform verification](tests/cross-platform-validation.md) for executed
checks, feature coverage, known accuracy limits, and native acceptance still needed.

The shared correction planner is in [src/dictionary/mod.rs](src/dictionary/mod.rs), with
spelling in [src/spell/mod.rs](src/spell/mod.rs) and completion/lists in
[src/complete.rs](src/complete.rs). [src/platform/engine](src/platform/engine)
owns typing, cancellation, completion cycling, and undo across all platforms.
Its modules separate event handling, word state, correction planning, gestures,
injection, and layout switching; `platform.rs` defines the native adapter contract.
Native adapters handle capture/injection; [src/layout](src/layout) handles layout backends.

Add real correction reports to [tests/data/corrections.tsv](tests/data/corrections.tsv).
Optional sequence and application-mode columns exercise language history across
words, switches between English and Hebrew, and layout-only behavior. A different
sequence or application mode resets history, matching the engine's cancellation.
The corpus separates unwanted, missed, and wrong corrections; it is a regression
check, not an estimate of accuracy for all typing. Engine tests use a simulated
screen; focus benchmarks require a desktop session.

[CI](.github/workflows/ci.yml) checks formatting, tests, Clippy, release builds, and
release CLI behavior on Linux, macOS, and Windows. The manual
[Binaries workflow](.github/workflows/binaries.yml) checks the release notes,
audits dependencies, runs the optimized suites and selected stress tests,
then stages downloads and verifies their checksums. It can create a GitHub
release. It signs and notarizes
the supported downloads when repository credentials are configured.
See [DISTRIBUTION.md](DISTRIBUTION.md) for the release steps and signing secrets.
`make help` and `.\deploy.ps1 -Target help` list build, install, and service targets.

## Dictionary expansion

`en_dict.txt` and `en_tech.txt` include curated programming terms, tools, formats,
and infrastructure names. `en_tech.txt` is merged at build time and explicitly
protected from spelling changes even when a term is absent from the frequency list.
These additions enable wrong-layout recovery without inventing frequency rankings
or promoting jargon into general-purpose spelling suggestions. Their unchanged English readings are covered by the correction corpus.

Spelling correction also considers missing, extra, or wrong first letters
on longer words, including later typos when the edit budget permits. Layout
correction recognizes supported Hebrew prefix stacks when the dictionary stem
has at least three letters and frequency rank at most 75,000; the full word must
have at least five letters. These inferred forms never override an exact
current-layout word when the layout is known.

Build-time preprocessing merges, deduplicates, and sorts dictionary entries for
binary search. Source dictionary order therefore does not affect lookup speed.
Do not reorder `en_freq.txt` or `he_freq.txt`: their line order defines frequency
rank, which controls correction decisions. Generated frequency blobs are sorted
by word while preserving those ranks.

English additions come from the expanded US and British **ESDB/SCOWL
2026.02.25 large dictionaries** (size 70), including their inflected forms.
The source snapshot is pinned to
[`71d7dd07676edb60ade43552e10b41314b7e9287`](https://github.com/en-wl/wordlist-diff/tree/71d7dd07676edb60ade43552e10b41314b7e9287).
Only lowercase alphabetic spellings of 2–64 characters are imported. Capitalized
names, affix flags, phrases and possessive spellings are excluded; productive
possessives remain handled by the correction engine. This import adds **15,387**
spellings, taking `en_dict.txt` from **370,436 to 385,823** entries.

Hebrew additions come from [Wiktionary's structured Hebrew dictionary via
Kaikki.org](https://kaikki.org/dictionary/Hebrew/index.html), extracted on
2026-10-30 from the 2026-10-01 Wiktionary dump. Both headwords and explicitly listed
inflections are imported. Niqqud is removed, geresh/gershayim are normalized, and
construct-state trailing maqaf markers are removed. Internal hyphens and spaces
are never deleted to manufacture single words. Names, roots, affix templates,
extraction-error forms, and senses marked historical, rare or nonstandard are
excluded. This adds **21,419** forms, taking `he_dict.txt` from **494,755 to 516,174**
entries. No inflections are generated by ReCast's importer.

These imports do not require membership in the smaller frequency lists. Existing
entries and their byte order are preserved; **frequency files and ranks are never
modified**. The full dictionary index is rebuilt automatically during compilation.
Measure explicit search latency against the expanded dictionaries with:

```bash
cargo test --release benchmark_explicit_dictionary_correction -- --ignored --nocapture
```

Adding vocabulary does not make an unranked word a frequent automatic spelling
suggestion; completion and explicit correction can use unranked entries.

To download and repeat the import (Python 3 and curl, no Python packages):

```bash
python3 scripts/expand_dictionary.py --download
python3 scripts/expand_dictionary.py --check
```

Sources are cached under `target/dictionary-sources`; use `--cache-dir PATH` to
retain them elsewhere. Keep the cached Hebrew snapshot: its upstream URL is
updated periodically. A changed upstream checksum is rejected until the snapshot
and extraction results have been reviewed. `--check` verifies source checksums and
reports any eligible source entries still missing from the bundled dictionaries.

ESDB's redistribution notice is in [licenses/esdb.txt](licenses/esdb.txt).
Earlier SCOWL notices remain in [licenses/scowl.txt](licenses/scowl.txt).
The added Hebrew data is CC BY-SA 4.0, with its source, changes and full license in
[licenses/hebrew-wiktionary.txt](licenses/hebrew-wiktionary.txt); each added form's
source article is recorded in
[licenses/hebrew-wiktionary-entries.tsv](licenses/hebrew-wiktionary-entries.tsv).
Release `LICENSES.txt` includes these notices and the attribution table. The
application's Rust source remains Apache-2.0.

## License

Application code: Apache-2.0 — see [LICENSE](LICENSE).

Bundled data has separate terms. See the notices for the
[English base list](licenses/english-words.txt),
[Hspell-derived Hebrew base list](licenses/hspell.txt),
[English and Hebrew frequency lists](licenses/frequencywords.txt), and
[Leipzig phrase and intent statistics](licenses/leipzig.txt).

Native editing checks, including rapid Space/Enter, chat sends, focus interruption,
selection undo, and mixed-language text, are documented in
[the native test protocol](tests/native-ui.md). The disposable
[browser fixture](tests/native-editing.html) records local traces; it does not
simulate physical keyboard capture.

### Omega stress tests

Run `make impossible-minute` for 2,048 bilingual sessions with simulated
editor failures. Use `RECAST_MINUTE_SEED=42 make impossible-minute` to replay
one session. `make omega-stress` also runs two million structured-token cases
and two million spelling comparisons. The [engineering ledger](OMEGA-LEDGER.md)
records measurements, known errors and the limits of these simulations.

### Offline correction calibration

Run `cargo test --release --bin recast continuation_report -- --ignored --nocapture`
to compare phrase discounts on single omissions and adjacent transpositions.
The report separates expected continuations from other plausible endings and
checks intact words in both groups. The 32-point setting corrected 222 of 340
simulated slips in expected continuations, up from 204 at eight points. Wrong
replacements fell from 22 to 17. Increasing to 36 gave no further improvement.
At 40, four additional slips were fixed. We chose 32 to limit how far a phrase
can override typing evidence. These results measure the tuning set only.

Run `make calibrate > /tmp/recast-calibration.txt` to replay the bundled synthetic
corpora through the automatic correction pipeline. This is an ignored Rust test,
not a running-app command. It uses shipped test defaults, embedded dictionaries,
no personal data, and a simulated successful layout switch. It never captures
keys, changes the OS layout, writes personal statistics, or retunes the app.
You can also run the Cargo command shown in the `calibrate` Makefile target.

The tab-separated report keeps the development corpus (`corrections.tsv`) and
independent evaluation corpus (`evaluation.tsv`) separate. Desired output labels
remain authoritative: documented existing failures and baseline updates are not
counted as successes. Do not tune against the independent evaluation corpus;
use it to check a change chosen on development data, then add fresh held-out cases.
These are synthetic regression examples, not representative typing samples.

Each experiment changes one required-lead family: English spelling, Hebrew
spelling, bilingual competition, or joint intent. Scales 0.50, 0.75, and 1.25
multiply that family's current score gap (50% lower, 25% lower, 25% higher).
Spelling families include both candidate separation and keep-original separation.
Their normalized evidence uses the experimental gap too, so downstream joint
ranking evaluates the same experimental policy. Search budgets, candidate windows,
dictionary protections, preference gates, and all other thresholds stay fixed.
The report reruns the pipeline; it does not infer acceptance from saved margins.
No-candidate and preference rejections are counted but not relaxed.

Every experiment runs with and without phrase context, split by **input layout**
English/Hebrew and combined. Language history remains enabled in both modes.
Named sequences retain each replay's actual visible outputs, so changed earlier
corrections can affect later decisions. Context resets at sequence and application
mode boundaries, matching the existing corpus tests. Isolated rows have no phrase
history. This models successful application of each proposed correction; live
injection failures, undo behavior, and manual correction are outside its scope.

Report rows:

- `summary`: corpus, context, threshold family, scale, input layout, correct fixes,
  unwanted changes to already-correct text, wrong replacements of typos, missed
  fixes, correctly unchanged text, precision %, recall %, recovered fixes, newly
  introduced false corrections, and lost previously correct outcomes.
- `abstention`: corpus, context, family, scale, layout, reason, count.
  `untagged_unchanged` includes protected/valid text and decisions without an
  abstention tag; it is not evidence of a threshold failure.
- `change`: corpus, context, family, scale, source line, original, desired,
  baseline output, experimental output, and baseline abstention reason.
  Text is debug-escaped. Only checked-in synthetic text appears here.

Precision is correct fixes divided by all applied text changes. Recall is correct
fixes divided by all cases needing a change, including wrong replacements.
Undefined ratios print `n/a`. A recovered fix was unchanged at baseline and now
matches its label. An introduced false correction was not a false correction at
baseline. `lost` counts baseline-correct outcomes that become incorrect, including
new abstentions. Counts are paired within the same corpus and context mode.
Inspect changed cases as well as totals: moving one wrong replacement to another
is still an error even though it does not increase the introduced count.

Use the report to propose a deliberate, reviewed threshold change. The aggregate
`abstains.txt` counters contain no labels and are not calibration training data.
