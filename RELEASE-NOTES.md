# ReCast 0.9.0

ReCast fixes English and Hebrew keyboard-layout mistakes as you type. This release expands bilingual spelling and completion, adds more control over corrections, and improves how ReCast handles continued typing during edits.

## Typing and corrections

- Expanded the English and Hebrew dictionaries, with broader coverage for inflected words, repeated or misplaced letters, missing spaces in reviewed phrases, and English contractions.
- Improved bilingual completion and spelling suggestions. On macOS, a caret-side preview shows available suggestions in supported text fields.
- ReCast checks completed words while you keep typing. In supported editors, it verifies the text around the caret before applying a correction or undo and preserves following text when it can verify the whole edit.
- Use configurable shortcuts to cycle suggestions, undo a correction, or manually convert the last word. Enter dismisses the macOS preview and never starts an automatic rewrite.
- Completion honors the longest saved abbreviation and preserves any punctuation outside the matching key.

## Controls and setup

- Choose Full, Layout only, Manual only, or Off per application. Settings also offer a language preference, spelling sensitivity, and a correction preview.
- ReCast warns when it cannot save the correction switch. The change still takes effect for the current session.
- Manage ignored words, learned exceptions, and abbreviations with the word-rule editors. Recent corrections can show why an edit was chosen and let you ignore words that ReCast corrected for spelling.
- The macOS menu bar and Windows tray include guided setup and optional practice. On Linux, ReCast can use verified AT-SPI editing and supported Wayland virtual keyboards. GNOME Wayland users can install the accompanying Shell extension for live layout detection and switching.
- On Linux, `recast --stop` also stops the control window and terminal dashboard.

## Downloads

Choose `ReCast.app.zip` for macOS (Apple Silicon or Intel), `ReCast.exe` for Windows x86-64, or `recastLinux` for Linux x86-64. Enable English and Hebrew keyboards before setup. See the [installation guide](https://github.com/orisup1/recast#install) for platform permissions and Linux desktop requirements.

Quit the running copy before replacing it. ReCast reads your existing settings and word rules after an upgrade.

ReCast processes text locally. Dictionaries are built in. Verify downloads against `SHA256SUMS`. Bundled dictionary credits are in `LICENSES.txt`.
