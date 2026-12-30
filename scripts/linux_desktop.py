#!/usr/bin/env python3
"""Optional ReCast desktop adapter. JSON lines on private parent-owned pipes only.

Requires PyGObject and the Atspi 2.0 introspection package. Text reads are bounded
to an explicit selection or the expected captured suffix; focus snapshots contain
application/focus metadata only.
"""
from collections import namedtuple
import json
import os
import secrets
import sys
import time

MAX_TEXT = 65536
MAX_REQUEST = 524288
TintAnchor = namedtuple("TintAnchor", "node start end expires")


def replacement_target(snapshot, target):
    """Keep a protected field distinct from unavailable native editing support."""
    before = snapshot()
    if before is None:
        return None
    try:
        target()
    except PermissionError:
        return {'blocked': True}
    except ValueError:
        # Only a stable, explicitly unsupported control allows keyboard replay.
        return dict(before, unsupported=True) if snapshot() == before else {'blocked': True}
    return before if snapshot() == before else {'blocked': True}


def range_matches(target, start, expected, valid):
    # The provider can block long enough for focus or the request deadline to change.
    return valid() and target.text(start, start + len(expected)) == expected and valid()


def inserted_range_matches(target, start, replacement, original, count, valid, *,
                           prefix='', allow_typing=False):
    # If insertion overwrote the original, an identical word just beyond it
    # can still make the range look correct. Check growth before reading or
    # deleting that word. Only a rollback during typing allows extra growth.
    if not valid():
        return False
    growth = target.character_count() - count
    if growth < len(replacement) or (not allow_typing and growth != len(replacement)):
        return False
    # A slow range read can return a stale result after the editor has
    # already removed the original. Recheck before deleting or rolling back.
    return (range_matches(target, start, prefix + replacement + original, valid)
            and target.character_count() == count + growth and valid())


def selection_matches(target, expected, valid):
    """Read only the requested range, even when the user selects something else."""
    start, length, text = expected
    offsets = start, start + length
    return (start >= 0 and 0 < length == len(text) <= MAX_TEXT
            and valid() and target.selection_offsets() == offsets
            and range_matches(target, start, text, valid)
            and target.selection_offsets() == offsets and valid())


def replace_selection(target, expected, replacement, valid):
    """Insert before deleting: failed insertion can never erase the original."""
    # shortcut: AT-SPI edits are not atomic; use a native transaction if one becomes available.
    start, length, original = expected
    end = start + length
    if not valid():
        return False
    count = target.character_count()
    if end > count or not selection_matches(target, expected, valid):
        return False
    # A provider may have returned the old selection even though composition
    # replaced it in place. Offsets and character count alone cannot detect it.
    if not selection_matches(target, expected, valid):
        return False
    if not target.insert(start, replacement):
        return False
    inserted = len(replacement)
    # Check the exact affected range before any deletion. A concurrent editor
    # change or failed read stops here, retaining the original text.
    if not inserted_range_matches(target, start, replacement, original, count, valid):
        return False
    # Insertion can leave the selection fixed, shift it with the original,
    # extend it, or collapse it at an edit boundary. Check offsets only:
    # another selection may contain unrelated text.
    split = start + inserted
    shifted_end = end + inserted
    offsets = target.selection_offsets()
    if offsets not in ((start, end), (split, shifted_end), (start, shifted_end),
                       (start, split), (start, start), (split, split),
                       (end, end), (shifted_end, shifted_end)):
        if inserted_range_matches(target, start, replacement, original, count, valid):
            target.delete(start, split)
        return False
    # The selection query can dispatch a same-length host edit. Verify
    # both the inserted prefix and the original again before deleting.
    if not inserted_range_matches(target, start, replacement, original, count, valid):
        return False

    def reselect(text):
        # Deletion can dispatch another edit before the provider returns.
        # Never reclaim a selection that moved during the edit or rollback.
        finish = start + len(text)
        allowed = (offsets, (start, finish), (start, start), (finish, finish))
        return (valid() and target.character_count() == count - length + len(text)
                and range_matches(target, start, text, valid)
                and target.selection_offsets() in allowed and valid()
                and target.select(start, finish) and valid())

    if not target.delete(split, shifted_end):
        # Roll back only the verified inserted prefix, never guessed offsets.
        if (inserted_range_matches(target, start, replacement, original, count, valid)
                and target.delete(start, split)):
            reselect(original)
        return False
    return reselect(replacement)


def suffix_change(expected, replacement):
    """Return insertion offset, inserted text and deletion span after insertion."""
    left = 0
    for old, new in zip(expected, replacement):
        if old != new:
            break
        left += 1
    right = 0
    for old, new in zip(reversed(expected[left:]), reversed(replacement[left:])):
        if old != new:
            break
        right += 1
    removed = expected[left:len(expected) - right]
    added = replacement[left:len(replacement) - right]
    # An adjacent transposition needs one moved letter. Keep the other
    # in its original place through both provider calls.
    if len(removed) == 2 and removed == added[::-1]:
        return left, added[0], left + 2, left + 3
    split = left + len(added)
    return left, added, split, split + len(removed)


def replace_suffix(target, expected, replacement, valid, begin=lambda start: None):
    """Replace only captured text immediately before an unselected caret.

    Pure insertions and deletions take one operation. For substitutions, insert
    first and recheck the entire range and caret before deleting. An interrupted
    transaction must never fall back to blind key replay, even on failure.
    """
    if not expected or not replacement or not valid() or target.has_selection():
        return False
    caret = target.caret()
    count = target.character_count()
    if not 0 <= caret <= count:
        return False
    start = caret - len(expected)
    if start < 0 or target.text(start, caret) != expected:
        # Capture can run before the app publishes the trigger Space. Keep
        # the original anchor and wait only for one insertion at that caret.
        start += 1
        if (not expected.endswith(' ') or len(expected) <= 1 or start < 0
                or target.text(start, caret) != expected[:-1]):
            return False
        deadline = time.monotonic() + 0.012
        while time.monotonic() < deadline and valid() and not target.has_selection():
            position = target.caret()
            current_count = target.character_count()
            if position == caret + 1 and current_count == count + 1:
                if target.text(start, position) != expected:
                    return False
                caret, count = position, current_count
                break
            if position != caret or current_count != count:
                return False
            time.sleep(0.001)
        else:
            return False
    if target.character_count() != count:
        return False
    if target.caret() != caret or target.has_selection() or not valid():
        return False
    offset, added, remove_start, remove_end = suffix_change(expected, replacement)
    # Host autocorrection may finish during the first read without changing
    # the caret or length. Recheck the entire tracked range before any write.
    if (not range_matches(target, start, expected, valid)
            or target.caret() != caret or target.has_selection()
            or target.character_count() != count or not valid()):
        return False
    if expected == replacement:
        return True

    inserted = len(added)
    position = start + offset

    def insertion_matches(allow_typing=False):
        return inserted_range_matches(target, start, added, expected[offset:], count, valid,
                                      prefix=expected[:offset], allow_typing=allow_typing)

    begin(start)
    # The last caret/selection query can dispatch an IME commit without
    # changing the character count. Bind the first write to the full suffix
    # and the original field once more after those calls.
    if (not valid() or target.caret() != caret or target.has_selection()
            or not range_matches(target, start, expected, valid)):
        return False
    if inserted:
        if not target.insert(position, added):
            return False
        # An interrupted edit can roll back only its own verified
        # insertion. Verify both untouched edges too, including following words.
        after_insert = target.caret() if insertion_matches() and not target.has_selection() else None
        if (after_insert not in (caret, caret + inserted)
                or not valid() or target.character_count() != count + inserted or not valid()):
            if insertion_matches(allow_typing=True):
                target.delete(position, position + inserted)
            return False
        # A same-size change during the caret query can leave stale
        # deletion offsets. Never remove text from an unverified range.
        if not insertion_matches():
            return False
        # The intermediate text is already the verified final result.
        if remove_start == remove_end and after_insert == caret + inserted:
            return True
    if remove_start != remove_end and not target.delete(start + remove_start, start + remove_end):
        if inserted and insertion_matches():
            target.delete(position, position + inserted)
        return False
    end = start + len(replacement)
    if (not valid() or target.character_count() != count + len(replacement) - len(expected)
            or not range_matches(target, start, replacement, valid) or target.has_selection()):
        return False
    position = target.caret()
    if position == end:
        return not target.has_selection() and valid()
    # A provider may leave its caret at the old position on deletion.
    # Don't move it if the user edited or selected text during the query.
    if (position not in (caret, caret + inserted)
            or not valid() or target.character_count() != count + len(replacement) - len(expected)
            or not range_matches(target, start, replacement, valid)
            or target.caret() != position or target.has_selection()
            or not valid() or not target.set_caret(end)):
        return False
    return target.caret() == end and not target.has_selection() and valid()


def children_before(parent, deadline, limit=None):
    """Stop before another provider call after the initial focus scan expires."""
    if time.monotonic() >= deadline:
        return
    count = parent.get_child_count()
    for index in range(count if limit is None else min(count, limit)):
        if time.monotonic() >= deadline:
            break
        child = parent.get_child_at_index(index)
        if child is not None and time.monotonic() < deadline:
            yield child


def preview_matches(target, start, expected, valid):
    """Only disclose an original while the same suffix is still undoable."""
    def unchanged():
        return (valid() and not target.has_selection()
                and target.caret() == start + len(expected))

    return (start >= 0 and 0 < len(expected) <= MAX_TEXT
            and range_matches(target, start, expected, unchanged))


def tint_rect(rect, length):
    """AT-SPI can return an empty caret, the field, or invalid coordinates."""
    if (rect is None or not 2 <= rect.height <= 200
            or not 2 <= rect.width <= min(2400, length * rect.height * 1.5)
            or max(abs(rect.x), abs(rect.y)) > 100000):
        return None
    return rect.x - 2, rect.y, rect.width + 4, rect.height


def tint_opacity(seconds):
    return 0.24 * max(0, min(seconds / .078, 1, (.650 - seconds) / .364))


def gtk_tint(gi, wayland):
    """Optional GTK 3 overlay. A regular Wayland toplevel cannot be positioned."""
    gi.require_version('Gtk', '3.0')
    gi.require_version('Gdk', '3.0')
    if wayland:
        gi.require_version('GtkLayerShell', '0.1')
        from gi.repository import GtkLayerShell as layer
    from gi.repository import Gtk, Gdk
    if not Gtk.init_check(None)[0] or (wayland and not layer.is_supported()):
        return None
    display = Gdk.Display.get_default()
    screen = Gdk.Screen.get_default()
    visual = screen.get_rgba_visual()
    if visual is None or not screen.is_composited():
        return None
    css = Gtk.CssProvider()
    css.load_from_data(b'window {background: #45c6a4; border-radius: 4px; border: none; box-shadow: none;}'
                       b'window.undo {background: #ffad26;} window.badge {background: #303238;}'
                       b'window.badge label {color: white; font: bold 11px sans-serif;}'
                       b'window.preview label {color: #ffd488;}')

    def show(x, y, width, height, undo=False, badge=None, duration=.650, preview=False):
        monitor = display.get_monitor_at_point(x, y)
        if not monitor:
            return None
        frame = monitor.get_geometry()
        if badge:
            x = max(frame.x, min(x, frame.x + frame.width - width))
        if not (frame.x <= x and frame.y <= y and x + width <= frame.x + frame.width
                and y + height <= frame.y + frame.height):
            return None
        window = Gtk.Window(type=Gtk.WindowType.TOPLEVEL if wayland else Gtk.WindowType.POPUP)
        window.set_visual(visual)
        window.set_accept_focus(False)
        window.set_focus_on_map(False)
        window.set_decorated(False)
        window.set_resizable(False)
        window.set_default_size(width, height)
        window.get_style_context().add_provider(css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
        if badge:
            window.get_style_context().add_class('badge')
            label = Gtk.Label(label=badge)
            label.get_style_context().add_provider(css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
            if preview:
                window.get_style_context().add_class('preview')
                label.set_ellipsize(3)  # Pango.EllipsizeMode.END
            window.add(label)
            label.show()
        elif undo:
            window.get_style_context().add_class('undo')
        if wayland:
            layer.init_for_window(window)
            layer.set_monitor(window, monitor)
            layer.set_layer(window, layer.Layer.OVERLAY)
            layer.set_exclusive_zone(window, -1)
            layer.set_keyboard_mode(window, layer.KeyboardMode.NONE)
            for edge, margin in [(layer.Edge.TOP, y - frame.y), (layer.Edge.LEFT, x - frame.x)]:
                layer.set_anchor(window, edge, True)
                layer.set_margin(window, edge, margin)
        else:
            window.move(x, y)
        window.set_opacity(0)
        window.realize()
        window.get_window().set_pass_through(True)
        started = time.monotonic()

        def tick(widget, _clock):
            elapsed = time.monotonic() - started
            lifetime = min(duration, .600) if badge else duration
            widget.set_opacity(tint_opacity(elapsed * .650 / lifetime) * (3.7 if badge else 1))
            return elapsed < lifetime

        window.tint_tick = None
        if Gtk.Settings.get_default().get_property('gtk-enable-animations'):
            window.tint_tick = window.add_tick_callback(tick)
        else:
            # The edit's existing expiry timer also dismisses static feedback.
            window.set_opacity(.89 if badge else .24)
        window.show()
        return window
    return show


def consume_requests(buffer, data, dispatch):
    """Process coalesced notifications and RPCs without losing an incomplete line."""
    buffer.extend(data)
    while b'\n' in buffer:
        end = buffer.index(b'\n') + 1
        if end > MAX_REQUEST:
            return False
        line = buffer[:end]
        del buffer[:end]
        try:
            request = json.loads(line)
        except ValueError:
            return False
        if not isinstance(request, dict):
            return False
        try:
            answer = dispatch(request)
        except Exception:
            answer = None
        if not request.get('notify'):
            print(json.dumps({'sequence': request.get('sequence'), 'answer': answer}), flush=True)
    return len(buffer) <= MAX_REQUEST


def main():
    import gi
    gi.require_version('Atspi', '2.0')
    from gi.repository import Atspi, Gio, GLib
    Atspi.init()
    Atspi.set_timeout(50, 100)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    focus = None
    revision = 0
    session = secrets.token_hex(16)
    deadline = 0.0

    wayland = os.environ.get('XDG_SESSION_TYPE') == 'wayland'
    shell = wayland and 'GNOME' in os.environ.get('XDG_CURRENT_DESKTOP', '').upper()
    overlays = []
    last_edit = None
    renderer = None
    if not shell:
        try:
            renderer = gtk_tint(gi, wayland)
        except Exception:
            pass  # Optional presentation must never disable editing.

    def dismiss():
        nonlocal last_edit
        last_edit = None
        while overlays:
            overlays.pop().destroy()

    def shell_feedback(method, argument=None):
        # Display-only calls, including calls to an older extension, must
        # never hold up a subsequent focus or replacement request.
        try:
            bus.call('org.recast.Gnome', '/org/recast/Gnome', 'org.recast.Gnome',
                     method, argument, None, Gio.DBusCallFlags.NO_AUTO_START, 50, None, None)
        except Exception:
            pass

    def fade():
        nonlocal last_edit
        if not last_edit:
            return
        last_edit = None
        if shell:
            shell_feedback('Fade')
        if not overlays or overlays[0].tint_tick is None:
            dismiss()
            return
        fading = [(window, window.get_opacity()) for window in overlays]
        for window, _ in fading:
            window.remove_tick_callback(window.tint_tick)
        started = time.monotonic()

        def step():
            gain = max(0, 1 - (time.monotonic() - started) / .064)
            for window, opacity in fading:
                if window in overlays:
                    if gain:
                        window.set_opacity(opacity * gain)
                    else:
                        overlays.remove(window)
                        window.destroy()
            return bool(gain)

        GLib.timeout_add(16, step)

    def changed(event, *_args):
        nonlocal focus, revision
        fade()
        dismiss()
        revision += 1
        if event.detail1:
            focus = event.source
        elif focus == event.source:
            focus = None

    listener = Atspi.EventListener.new(changed)
    listener.register('object:state-changed:focused')

    def gnome(method, argument=None):
        value = bus.call_sync('org.recast.Gnome', '/org/recast/Gnome',
                              'org.recast.Gnome', method, argument,
                              GLib.VariantType('(s)'), Gio.DBusCallFlags.NO_AUTO_START,
                              50, None)
        return json.loads(value.unpack()[0])

    def current():
        if focus is None:
            return None
        # Focus events are dispatched by this same main loop. Synchronous edit
        # requests must query current state rather than an unprocessed cache.
        focus.clear_cache()
        states = focus.get_state_set()
        if not states.contains(Atspi.StateType.FOCUSED) or states.contains(Atspi.StateType.DEFUNCT):
            return None
        parent = focus
        active = False
        for _ in range(32):
            if parent is None:
                break
            active = parent.get_state_set().contains(Atspi.StateType.ACTIVE)
            if active:
                break
            parent = parent.get_parent()
        if not active:
            return None
        return focus

    def snapshot():
        node = current()
        if node is None:
            return None
        pid = node.get_process_id()
        app = os.path.basename(os.readlink(f'/proc/{pid}/exe'))
        return {'id': f'a11y:{session}:{revision}', 'app': app,
                'blocked': node.get_role() == Atspi.Role.PASSWORD_TEXT}

    class Target:
        def __init__(self, node):
            self.node = node
            states = node.get_state_set()
            if node.get_role() == Atspi.Role.PASSWORD_TEXT:
                raise PermissionError('Password fields cannot be edited')
            if not states.contains(Atspi.StateType.EDITABLE):
                raise ValueError('Not an editable field')
            self.reader = node.get_text_iface()
            self.writer = node.get_editable_text_iface()
            if self.reader is None or self.writer is None:
                raise ValueError('Editable text unavailable')

        def selection_offsets(self):
            count = self.reader.get_n_selections()
            if count == 0:
                caret = self.caret()
                return caret, caret
            if count != 1:
                return None
            selected = self.reader.get_selection(0)
            return selected.start_offset, selected.end_offset

        def selection(self):
            offsets = self.selection_offsets()
            if offsets is None:
                return None
            start, end = offsets
            if start < 0 or not 0 < end - start <= MAX_TEXT:
                return None
            text = self.text(start, end)
            if (len(text.encode('utf-8')) > MAX_TEXT or len(text) != end - start
                    or self.selection_offsets() != offsets):
                return None
            return start, end - start, text

        def caret(self):
            return self.reader.get_caret_offset()

        def character_count(self):
            return self.reader.get_character_count()

        def set_caret(self, offset):
            return self.reader.set_caret_offset(offset)

        def has_selection(self):
            return self.reader.get_n_selections() != 0

        def text(self, start, end):
            return Atspi.Text.get_text(self.reader, start, end)

        def insert(self, start, text):
            return self.writer.insert_text(start, text, len(text.encode('utf-8')))

        def delete(self, start, end):
            return self.writer.delete_text(start, end)

        def select(self, start, end):
            if self.reader.get_n_selections():
                return self.reader.set_selection(0, start, end)
            return self.reader.add_selection(start, end)

    def shell_preview(rect, original, duration):
        # Keep the word out of D-Bus parameters and off disk. Only the Shell
        # process receives the read end, never a separately claimed helper name.
        data = original.encode('utf-8')
        if not 0 < len(data) <= 256:
            return
        read, write = os.pipe()
        with os.fdopen(read, 'rb') as reader:
            with os.fdopen(write, 'wb') as writer:
                writer.write(data)
            fds = Gio.UnixFDList.new()
            handle = fds.append(reader.fileno())
        bus.call_with_unix_fd_list(
            'org.gnome.Shell', '/org/recast/Gnome', 'org.recast.Gnome', 'UndoPreview',
            GLib.Variant('(iiiihu)', (*rect, handle, int(duration * 1000))),
            None, Gio.DBusCallFlags.NO_AUTO_START, 50, fds, None, None)

    def paint(edit, ranges, undo, badge, preview, expires):
        def valid():
            return (edit is last_edit and time.monotonic() <= edit.expires
                    and current() == edit.node and edit.node.get_role() != Atspi.Role.PASSWORD_TEXT)

        try:
            if not valid():
                return False
            rects = []
            reader = edit.node.get_text_iface()
            for start, length in ranges:
                if time.monotonic() > edit.expires:
                    return False
                bounds = reader.get_range_extents(start, start + length, Atspi.CoordType.SCREEN)
                rect = tint_rect(bounds, length)
                if rect:
                    rects.append(rect)
            if not rects:
                return False
            if preview:
                if not preview_matches(Target(edit.node), edit.start, preview['expected'], valid):
                    return False
                badge = preview['original']
            elif not valid():
                return False
            duration = expires - time.time() if preview else .650
            if duration <= 0 or time.monotonic() > edit.expires:
                return False
            if shell:
                if preview:
                    shell_preview(rects[0], badge, duration)
                elif len(rects) > 1:
                    shell_feedback('Spans', GLib.Variant('(a(iiii))', (rects,)))
                elif undo or badge:
                    shell_feedback('Feedback', GLib.Variant('(iiiibs)', (*rects[0], undo, badge or '')))
                else:
                    shell_feedback('Tint', GLib.Variant('(iiii)', rects[0]))
            elif renderer:
                GLib.timeout_add(int(duration * 1000), lambda: dismiss() if edit is last_edit else False)
                for rect in rects:
                    overlay = renderer(*rect, undo=undo, duration=duration)
                    if overlay is not None:
                        overlays.append(overlay)
                if overlays and badge:
                    x, y, width, height = rects[0]
                    size = min(480, max(32, 14 + len(badge) * 10)) if preview else 30
                    left = x if badge == 'HE' else x + width - size
                    for top in (y + height + 3, y - 21):
                        label = renderer(left, top, size, 18, badge=badge,
                                         duration=duration, preview=bool(preview))
                        if label is not None:
                            overlays.append(label)
                            break
        except Exception:
            pass  # Missing geometry or display support only suppresses the tint.
        return False

    def dispatch(request):
        nonlocal deadline, last_edit
        deadline = request['deadline']
        if time.time() >= deadline:
            return None
        action = request['action']
        if action == 'fade':
            fade()
            return True
        if action == 'tint':
            if not (renderer or shell) or request['focus'] != f'a11y:{session}:{revision}':
                return None
            preview = request.get('preview')
            if preview:
                start = preview['start']
                if (focus is None or not preview['original'].isprintable()
                        or not 0 < len(preview['original']) <= 64):
                    return None
                dismiss()
                last_edit = TintAnchor(focus, start, start + len(preview['expected']),
                                       time.monotonic() + .2)
            edit = last_edit
            ranges = request['ranges']
            if (edit and 0 < len(ranges) <= 64
                    and all(edit.start <= start < start + length <= edit.end for start, length in ranges)):
                badge = request.get('badge')
                GLib.idle_add(paint, edit, ranges, request.get('undo') is True,
                              badge if badge in ('EN', 'HE') else None,
                              preview, deadline - .2 + request['duration'])
            return True
        if action in ('replace_suffix', 'replace'):
            dismiss()
        if action == 'layout':
            return gnome('Snapshot')
        if action == 'switch':
            return gnome('Switch', GLib.Variant('(u)', (request['index'],)))
        if action == 'focus':
            return snapshot()
        if action == 'replacement_target':
            # Capability checks only: no text, selection, or caret reads.
            return replacement_target(snapshot, lambda: Target(current()))
        expected_id = request['focus']
        before = snapshot()
        if before is None or before['id'] != expected_id:
            return None
        try:
            target = Target(current())
        except PermissionError:
            return {'status': 'unchanged'} if action == 'replace_suffix' else None
        except ValueError:
            return {'status': 'unsupported'} if action == 'replace_suffix' else None
        if action == 'replace_suffix':
            expected, replacement = request['expected'], request['text']
            if (not isinstance(expected, str) or not isinstance(replacement, str)
                    or max(len(expected.encode('utf-8')), len(replacement.encode('utf-8'))) > MAX_TEXT
                    or '\x00' in expected + replacement):
                return {'status': 'rejected'}
            valid = lambda: snapshot() == before and time.time() < deadline
            anchor = None

            def begin(start):
                nonlocal anchor
                anchor = start

            applied = replace_suffix(target, expected, replacement, valid, begin)
            if not applied:
                return {'status': 'rejected' if anchor is not None else 'unchanged'}
            if anchor is not None:
                last_edit = TintAnchor(target.node, anchor, anchor + len(replacement),
                                       time.monotonic() + .2)
            return {'status': 'applied', 'start': anchor}
        if action == 'empty':
            return target.reader.get_character_count() == 0
        valid = lambda: snapshot() == before and time.time() < deadline
        if action == 'selection':
            selected = target.selection()
            return dict(zip(('start', 'length', 'text'), selected)) if selected and valid() else None
        if action != 'replace':
            return None
        expected = request['expected']
        expected = (expected['start'], expected['length'], expected['text'])
        replacement = request['text']
        if not replacement or len(replacement.encode('utf-8')) > MAX_TEXT or '\x00' in replacement:
            return None
        if not replace_selection(target, expected, replacement, valid):
            return None
        selected = expected[0], len(replacement), replacement
        if not selection_matches(target, selected, valid):
            return None
        return dict(zip(('start', 'length', 'text'), selected))

    buffer = bytearray()

    def incoming(_source, condition):
        if condition & (GLib.IO_HUP | GLib.IO_ERR):
            loop.quit()
            return False
        data = os.read(sys.stdin.fileno(), 65536)
        if not data or not consume_requests(buffer, data, dispatch):
            loop.quit()
            return False
        return True

    # A listener receives future changes, not the already-focused control.
    # Seed once from active windows so starting ReCast mid-session needs no
    # focus-changing warmup. Read states/identity only, never document text.
    seed_deadline = time.monotonic() + 0.5
    try:
        desktop = Atspi.get_desktop(0)
        pending = []
        for app in children_before(desktop, seed_deadline):
            for window in children_before(app, seed_deadline):
                if window.get_state_set().contains(Atspi.StateType.ACTIVE):
                    pending.append(window)
        visited = 0
        while pending and visited < 512 and time.monotonic() < seed_deadline:
            node = pending.pop()
            visited += 1
            states = node.get_state_set()
            if states.contains(Atspi.StateType.FOCUSED):
                focus = node
                break
            if not states.contains(Atspi.StateType.DEFUNCT):
                pending.extend(children_before(node, seed_deadline, limit=128))
    except (Exception,):
        pass

    loop = GLib.MainLoop()
    GLib.io_add_watch(sys.stdin.fileno(), GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, incoming)
    print('{"ready":true}', flush=True)
    loop.run()
    listener.deregister('object:state-changed:focused')
    Atspi.exit()


if __name__ == '__main__':
    main()
