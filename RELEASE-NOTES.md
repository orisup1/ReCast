# ReCast 0.11.0

ReCast corrects English and Hebrew keyboard-layout and spelling mistakes as
you type. This release makes corrections easier to spot, skip and undo.

## Typing and undo

- Hold **Shift** while pressing **Space** to leave just that word as typed.
  Double-tap **Ctrl** to undo as before. For immediate one-tap undo, choose
  **Use Right Ctrl for undo** in Settings or Practice. With the default
  shortcuts, double-tap moves to Left Ctrl.
- Supported editors briefly highlight a verified correction in mint and
  restored text in amber. An **EN** or **HE** badge shows a layout change.
  These cues leave document formatting intact.
- Undo can step back through consecutive verified spelling changes. ReCast
  checks the field, caret and following text before changing an earlier word.
  Recent corrections lets you resume corrections for a word after undo.

## Suggestions and reliability

- English and Hebrew suggestions give more weight to exact prefixes, phrases
  and saved vocabulary. Spelling alternatives can recover typos made on the
  wrong keyboard. On macOS, browse the preview by the caret and press **Space**
  to accept. Windows and Linux cycle choices in place.
- Automatic correction better protects capitalized names, rare short words
  and code declarations. It also recognizes more repeated letters and Hebrew
  final forms. Use the spelling shortcut for ambiguous words.
- Background searches reuse more work. ReCast rechecks pending edits when
  typing continues or focus changes. Linux checks the original text again
  before editing through AT-SPI.
- Settings show shortcut conflicts and previews. Practice guides you through
  correction, undo and completion. Personalization remains opt-in. Export
  saved personal data with `recast --export-personal-data NEW_DIRECTORY`.
  Exports can include sensitive text. Choose a private folder.

## Upgrading

Quit ReCast before replacing it. Choose `ReCast.app.zip` for Intel or Apple
Silicon Macs, `ReCast.exe` for Windows x86-64, or `recastLinux` for Linux
x86-64. On GNOME Wayland, update the bundled Shell extension to version 3
for undo and layout feedback. See the [installation guide](https://github.com/orisup1/recast#install)
for permissions and keyboard setup.

Existing settings and word rules remain in use. Each settings, word-list
or personal data file is limited to 8 MiB. Back up oversized files and
reduce them before upgrading. Older personal entries that look like paths,
identifiers or sensitive data may be omitted on the next save.

Text processing stays local. Verify downloads against `SHA256SUMS`.
Bundled notices are in `LICENSES.txt`.
