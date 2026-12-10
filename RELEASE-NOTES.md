# ReCast 0.10.0

ReCast fixes English and Hebrew keyboard-layout mistakes as you type. This release
keeps corrections responsive during continuous typing and expands bilingual
spelling and completion.

## Typing and corrections

- Automatic correction and suggestion searches run in the background. Supported
  editors can correct successive words while preserving text you type after them.
- Undo restores the original text and preserves following text when the editor
  can verify the full edit. Navigation, focus changes, and Enter cancel stale
  work. Enter keeps its normal behavior in the host app.
- Expanded spelling coverage includes contractions, missing spaces in reviewed
  phrases, and more English and Hebrew word forms. Completion supports custom
  abbreviations with punctuation and configurable shortcuts for cycling and undo.
- Choose Full, Layout only, Manual only, or Off per application. Settings include
  language preference and spelling sensitivity. Recent corrections explain why
  changes were made and let you manage ignored words.

## Platform improvements

- macOS shows completion and spelling suggestions in a caret-side preview in
  supported fields. Setup checks Accessibility and both keyboards.
- Windows verifies matching text and editability before changing native Edit and
  RichEdit controls. The tray includes guided setup and optional practice.
- Linux can edit verified AT-SPI fields and use supported Wayland virtual
  keyboards. The GNOME Shell extension provides live layout detection and
  switching on GNOME Wayland.

## Downloads

Choose `ReCast.app.zip` for Apple Silicon or Intel Macs, `ReCast.exe` for Windows
x86-64, or `recastLinux` for Linux x86-64. Quit the running copy before replacing
it. ReCast reads your existing settings and word rules after an upgrade. Enable
English and Hebrew keyboards before setup. See the [installation guide](https://github.com/orisup1/recast#install)
for setup and permissions.

ReCast processes text locally. Dictionaries are built in. Verify downloads against
`SHA256SUMS`. Bundled dictionary notices are in `LICENSES.txt`.
