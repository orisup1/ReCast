"""Selection safety checks without GI, a desktop, or user text."""
import unittest
from unittest.mock import Mock, call, patch
from linux_desktop import children_before, replace_selection, replace_suffix, replacement_target


class Target:
    def __init__(self):
        self.value = 'left akuo right'
        self.selected = (5, 4, 'akuo')
        self.fail_insert = False
        self.fail_delete = False
        self.deleted = []

    def selection(self): return self.selected
    def character_count(self): return len(self.value)
    def selection_offsets(self):
        if self.selected is None:
            return self.position, self.position
        start, length, _ = self.selected
        return start, start + length
    def text(self, start, end): return self.value[start:end]
    def insert(self, start, text):
        if self.fail_insert: return False
        self.value = self.value[:start] + text + self.value[start:]
        return True
    def delete(self, start, end):
        self.deleted.append((start, end))
        if self.fail_delete:
            self.fail_delete = False
            return False
        self.value = self.value[:start] + self.value[end:]
        return True
    def select(self, start, end):
        self.selected = (start, end-start, self.value[start:end])
        return True


class CapabilityTests(unittest.TestCase):
    def test_password_refusal_cannot_turn_into_keyboard_fallback(self):
        def protected():
            raise PermissionError('Password fields cannot be edited')
        self.assertEqual(replacement_target(lambda: {'id': 'password'}, protected), {'blocked': True})

    def test_supported_target_requires_stable_focus(self):
        focus = {'id': 'field', 'app': 'editor'}
        self.assertEqual(replacement_target(lambda: focus, lambda: None), focus)
        changes = iter([focus, {'id': 'other', 'app': 'editor'}])
        self.assertEqual(replacement_target(lambda: next(changes), lambda: None), {'blocked': True})
        unsupported = Mock(side_effect=ValueError('no editable text'))
        self.assertEqual(replacement_target(lambda: focus, unsupported), dict(focus, unsupported=True))
        changes = iter([focus, None])
        self.assertEqual(replacement_target(lambda: next(changes), unsupported), {'blocked': True})
        self.assertIsNone(replacement_target(lambda: None, lambda: self.fail('no focus')))


class FocusScanTests(unittest.TestCase):
    def test_scan_skips_disappeared_children_and_stops_at_deadline(self):
        child = object()
        parent = Mock()
        parent.get_child_count.return_value = 128
        parent.get_child_at_index.side_effect = [None, child]
        with patch('linux_desktop.time.monotonic', side_effect=[0, 0, 0, 0, 1]):
            self.assertEqual(list(children_before(parent, deadline=1)), [child])
        self.assertEqual(parent.get_child_at_index.call_args_list, [call(0), call(1)])


class SelectionTests(unittest.TestCase):
    def test_moved_selection_during_read_or_edit_is_not_taken_back(self):
        for operation in ['text', 'insert', 'delete']:
            with self.subTest(operation=operation):
                target = Target()
                expected = target.selection()
                original = getattr(target, operation)

                def move(*args):
                    result = original(*args)
                    target.select(0, 4)
                    return result

                setattr(target, operation, move)
                self.assertFalse(replace_selection(target, expected, 'שלום', lambda: True))
                self.assertEqual(target.selected, (0, 4, 'left'))
                if operation != 'delete':
                    self.assertEqual(target.value, 'left akuo right')

    def test_moved_selection_is_not_read_and_rollback_does_not_reselect(self):
        target = Target()
        expected = target.selection()
        target.select(0, 4)
        target.text = Mock(side_effect=AssertionError("unexpected text read"))
        self.assertFalse(replace_selection(target, expected, 'שלום', lambda: True))
        target.text.assert_not_called()

        target = Target()
        target.fail_delete = True
        delete = target.delete

        def move_during_rollback(start, end):
            if not delete(start, end):
                return False
            target.select(0, 4)
            return True

        target.delete = move_during_rollback
        self.assertFalse(replace_selection(target, expected, 'שלום', lambda: True))
        self.assertEqual(target.value, 'left akuo right')
        self.assertEqual(target.selected, (0, 4, 'left'))

    def test_shifted_selection_and_collapsed_caret_are_valid_provider_updates(self):
        for collapse in [False, True]:
            target = Target()
            insert = target.insert

            def shift(start, text):
                insert(start, text)
                target.position = start + len(text)
                if collapse:
                    target.selected = None
                else:
                    target.select(target.position, target.position + 4)
                return True

            target.insert = shift
            self.assertTrue(replace_selection(target, target.selection(), 'שלום🙂', lambda: True))
            self.assertEqual(target.selection(), (5, 5, 'שלום🙂'))

    def test_round_trip_preserves_surroundings(self):
        target = Target()
        before = target.value
        self.assertTrue(replace_selection(target, target.selection(), 'שלום🙂', lambda: True))
        self.assertEqual(target.value, 'left שלום🙂 right')
        self.assertTrue(replace_selection(target, target.selection(), 'akuo', lambda: True))
        self.assertEqual(target.value, before)

    def test_insert_failure_never_deletes(self):
        target = Target()
        target.fail_insert = True
        self.assertFalse(replace_selection(target, target.selection(), 'שלום', lambda: True))
        self.assertEqual(target.value, 'left akuo right')
        self.assertEqual(target.deleted, [])

    def test_delete_failure_rolls_back_verified_insert(self):
        target = Target()
        target.fail_delete = True
        self.assertFalse(replace_selection(target, target.selection(), 'שלום', lambda: True))
        self.assertEqual(target.value, 'left akuo right')
        self.assertEqual(target.selection(), (5, 4, 'akuo'))

    def test_stale_selection_or_focus_never_edits(self):
        for expected, valid in [((0, 4, 'left'), True), ((5, 4, 'akuo'), False)]:
            target = Target()
            self.assertFalse(replace_selection(target, expected, 'שלום', lambda: valid))
            self.assertEqual(target.value, 'left akuo right')

    def test_focus_change_after_insert_retains_original(self):
        target = Target()
        self.assertFalse(replace_selection(target, target.selection(), 'שלום',
                                           lambda: target.value == 'left akuo right'))
        self.assertEqual(target.value, 'left שלוםakuo right')
        self.assertEqual(target.deleted, [])

    def test_document_change_during_delete_never_selects_unrelated_text(self):
        for rollback in [False, True]:
            target = Target()
            target.fail_delete = rollback
            delete = target.delete

            def change_document(start, end):
                if not delete(start, end):
                    return False
                target.value = 'another document'
                target.selected = None
                return True

            target.delete = change_document
            self.assertFalse(replace_selection(target, target.selection(), 'שלום', lambda: True))
            self.assertIsNone(target.selection())


class SuffixTarget(Target):
    def __init__(self, value='left recieve Next'):
        super().__init__()
        self.value = value
        self.position = len(value)
        self.selected = None

    def caret(self): return self.position
    def has_selection(self): return self.selected is not None
    def set_caret(self, position):
        self.position = position
        return True
    def insert(self, start, text):
        if not super().insert(start, text): return False
        self.position += len(text)
        return True
    def delete(self, start, end):
        if not super().delete(start, end): return False
        self.position -= end - start
        return True


class TintTests(unittest.TestCase):
    def test_display_messages_never_consume_or_inject_a_reply(self):
        from linux_desktop import consume_requests, MAX_REQUEST
        buffer = bytearray()
        dispatch = Mock(side_effect=[None, RuntimeError(), 'field'])
        with patch('builtins.print') as output:
            self.assertTrue(consume_requests(buffer,
                b'{"action":"tint","notify":true}\n{"action":"fade","notify":true}\n{"act', dispatch))
            output.assert_not_called()
            self.assertTrue(consume_requests(buffer, b'ion":"focus","sequence":7}\n', dispatch))
            output.assert_called_once_with('{"sequence": 7, "answer": "field"}', flush=True)
        self.assertEqual(dispatch.call_count, 3)
        self.assertEqual(buffer, b'')
        self.assertFalse(consume_requests(buffer, b'x' * (MAX_REQUEST + 1), dispatch))

    def test_preview_checks_suffix_selection_focus_and_caret_without_editing(self):
        from linux_desktop import preview_matches
        target = SuffixTarget('🙂 תודה next')
        self.assertTrue(preview_matches(target, 2, 'תודה next', lambda: True))
        self.assertFalse(preview_matches(target, 2, 'תודה nest', lambda: True))
        focus = iter([True, False])
        self.assertFalse(preview_matches(target, 2, 'תודה next', lambda: next(focus)))
        target.set_caret(6)
        self.assertFalse(preview_matches(target, 2, 'תודה next', lambda: True))
        target.select(2, 6)
        self.assertFalse(preview_matches(target, 2, 'תודה', lambda: True))
        self.assertEqual(target.value, '🙂 תודה next')
        self.assertEqual(target.deleted, [])

    def test_tint_tracks_full_word_before_shared_prefix_and_following_typing(self):
        for old, new in [('recieve', 'receive'), ('akuo', 'שלום'), ('תודדה', 'תודה')]:
            target = SuffixTarget('🙂 ' + old + ' next')
            starts = []
            self.assertTrue(replace_suffix(target, old + ' next', new + ' next',
                                           lambda: True, starts.append))
            self.assertEqual(starts, [2])
            self.assertEqual(target.value, '🙂 ' + new + ' next')

    def test_gtk_tint_cannot_focus_or_intercept_clicks(self):
        from linux_desktop import gtk_tint
        for wayland in (False, True):
            with self.subTest(wayland=wayland):
                repo = Mock()
                repo.Gtk.init_check.return_value = (True, [])
                monitor = repo.Gdk.Display.get_default().get_monitor_at_point()
                monitor.get_geometry.return_value = Mock(x=-800, y=0, width=800, height=600)
                with patch.dict('sys.modules', {'gi.repository': repo}):
                    show = gtk_tint(Mock(), wayland)
                self.assertIsNone(show(10, 20, 60, 18))
                window = show(-700, 20, 60, 18)
                window.set_accept_focus.assert_called_once_with(False)
                window.set_focus_on_map.assert_called_once_with(False)
                window.get_window().set_pass_through.assert_called_once_with(True)
                window.show.assert_called_once()
                if wayland:
                    layer = repo.GtkLayerShell
                    layer.set_keyboard_mode.assert_called_once_with(window, layer.KeyboardMode.NONE)
                    layer.set_margin.assert_any_call(window, layer.Edge.LEFT, 100)
                else:
                    window.move.assert_called_once_with(-700, 20)
                undo = show(-700, 20, 60, 18, undo=True)
                undo.get_style_context().add_class.assert_called_with('undo')
                badge = show(-700, 41, 30, 18, badge='HE')
                repo.Gtk.Label.assert_called_once_with(label='HE')
                badge.get_style_context().add_class.assert_called_with('badge')
                badge.get_window().set_pass_through.assert_called_with(True)
                preview = show(-850, 41, 90, 18, badge='תודדה', duration=.4, preview=True)
                repo.Gtk.Label.assert_called_with(label='תודדה')
                preview.get_style_context().add_class.assert_called_with('preview')
                preview.get_window().set_pass_through.assert_called_with(True)
                repo.Gtk.Settings.get_default().get_property.return_value = False
                window.reset_mock()
                show(-700, 20, 60, 18)
                window.set_opacity.assert_called_with(.24)
                window.add_tick_callback.assert_not_called()

    def test_tint_rejects_missing_or_field_sized_bounds(self):
        from linux_desktop import tint_rect, tint_opacity
        rect = Mock(x=-100, y=22, width=54, height=18)
        self.assertEqual(tint_rect(rect, 5), (-102, 22, 58, 18))
        for width in [0, 1, 800]:
            rect.width = width
            self.assertIsNone(tint_rect(rect, 5))
        self.assertIsNone(tint_rect(None, 5))
        for seconds, alpha in [(0, 0), (.078, .24), (.286, .24), (.468, .12), (.65, 0)]:
            self.assertAlmostEqual(tint_opacity(seconds), alpha)


class InterruptedEditTests(unittest.TestCase):
    def test_final_source_check_precedes_insertion_and_pure_deletion(self):
        for replacement in ['receive ', 'reciev ']:
            for event in ['move-focus', 'commit', 'select']:
                with self.subTest(replacement=replacement, event=event):
                    source = SuffixTarget('recieve ')
                    other = SuffixTarget(source.value)
                    focused = source

                    def interrupt(_):
                        nonlocal focused
                        if event == 'move-focus':
                            focused = other
                        elif event == 'commit':
                            source.value = 'changed '
                        else:
                            source.select(0, 1)

                    self.assertFalse(replace_suffix(source, 'recieve ', replacement,
                                                    lambda: focused is source, interrupt))
                    self.assertEqual(source.deleted, [])
                    self.assertEqual(source.value, 'changed ' if event == 'commit' else 'recieve ')
                    self.assertEqual(other.value, 'recieve ')

    def test_same_length_composition_during_caret_read_blocks_second_write(self):
        target = SuffixTarget('recieve ')
        original = target.caret

        def commit():
            position = original()
            if target.value == 'receieve ':
                target.value = 'composed '
            return position

        target.caret = commit
        self.assertFalse(replace_suffix(target, 'recieve ', 'receive ', lambda: True))
        self.assertEqual(target.deleted, [])
        self.assertEqual(target.value, 'composed ')

    def test_same_size_host_edit_during_read_never_duplicates_text(self):
        for replacement in ['receive Next', 'שָׁלוֹם! 🙂']:
            target = SuffixTarget()
            read = target.text
            started = []

            def stale_read(start, end):
                value = read(start, end)
                target.text = read
                target.value = 'left receive Next'
                return value

            target.text = stale_read
            self.assertFalse(replace_suffix(target, 'recieve Next', replacement, lambda: True,
                                            started.append))
            self.assertEqual(target.value, 'left receive Next')
            self.assertEqual(started, [])

    def test_selection_query_may_replace_the_original_after_insertion(self):
        for old, new in [('akuo', 'HOST'), ('שלום', 'אבגד')]:
            with self.subTest(changed=old):
                target = Target()
                offsets = target.selection_offsets
                intermediate = 'left שלוםakuo right'

                def commit():
                    if target.value == intermediate:
                        target.value = intermediate.replace(old, new)
                    return offsets()

                target.selection_offsets = commit
                self.assertFalse(replace_selection(target, target.selection(), 'שלום', lambda: True))
                self.assertEqual(target.deleted, [])
                self.assertEqual(target.value, intermediate.replace(old, new))

    def test_caret_query_after_deletion_must_not_override_a_user_edit(self):
        for event in ['selection', 'composition', 'move']:
            with self.subTest(event=event):
                target = SuffixTarget('keyboard')
                # This provider does not update the caret on deletion.
                target.delete = Target.delete.__get__(target)
                target.set_caret = Mock(return_value=True)
                caret = target.caret

                def interrupt():
                    position = caret()
                    if target.value == 'keyboad':
                        if event == 'selection':
                            target.select(0, 2)
                        elif event == 'composition':
                            target.value = 'changed'
                        else:
                            target.position = 2
                    return position

                target.caret = interrupt
                self.assertFalse(replace_suffix(target, 'keyboard', 'keyboad', lambda: True))
                target.set_caret.assert_not_called()

    def test_composition_changes_selection_text_without_moving_offsets(self):
        target = Target()
        read = target.text

        def stale_read(start, end):
            value = read(start, end)
            target.text = read
            target.value = 'left אבגד right'
            return value

        target.text = stale_read
        self.assertFalse(replace_selection(target, target.selection(), 'שלום', lambda: True))
        self.assertEqual(target.value, 'left אבגד right')
        self.assertEqual(target.deleted, [])


class SeededSuffixTests(unittest.TestCase):
    def test_seeded_editor_interleavings(self):
        # Offset units are Unicode scalars here, including combining marks.
        # Include adjacent duplicate words and text beyond the caret.
        from collections import Counter
        from random import Random
        rng = Random(0xDEC19)
        fragments = ['', '🙂', 'זֶה', 'א?!', 'שָׁלוֹם!', 'e\u0301', 'word ']
        counts = Counter()
        failures = Counter()
        first = None
        for trial in range(100_000):
            case = rng.choice(['apply', 'host', 'lost-focus', 'selection', 'stale',
                               'refuse-insert', 'refuse-delete', 'lost-ack', 'typing'])
            size = rng.choice([0, 1, 31, 32, 33])
            suffix = (rng.choice(fragments[1:]) * size)[:size]
            old, new = rng.choice([('recieve ', 'receive '), ('akuo ', 'שלום '),
                                   ('שלוום ', 'שלום '), ('keyboad ', 'keyboard ')])
            # Fail the operation that actually changes this word. Single edits
            # no longer insert a copy of the word and then delete the original.
            add_only = old == 'keyboad '
            remove_only = old == 'שלוום '
            prefix = rng.choice(fragments) + old * rng.randrange(3)
            tail = rng.choice(fragments)
            old += suffix
            new += suffix
            original = prefix + old
            target = SuffixTarget(original + tail)
            target.position = len(original)
            expected = original
            if case == 'host':
                # Return a stale read exactly once while the host commits
                # a different spelling of the same scalar length.
                expected = prefix + 'X' + old[1:]
                read = target.text

                def stale(start, end):
                    value = read(start, end)
                    target.text = read
                    target.value = expected + tail
                    return value

                target.text = stale
            elif case == 'stale':
                old = 'X' + old[1:]
            elif case == 'selection':
                target.selected = (0, 1, target.value[0])
            elif case in ('refuse-insert', 'refuse-delete'):
                if remove_only or (case == 'refuse-delete' and not add_only):
                    target.fail_delete = True
                else:
                    target.fail_insert = True
            elif case == 'typing':
                operation = 'delete' if remove_only else 'insert'
                mutate = getattr(target, operation)

                def typing(*args):
                    mutate(*args)
                    pos = target.position
                    target.value = target.value[:pos] + '!' + target.value[pos:]
                    target.position += 1
                    return True

                setattr(target, operation, typing)
                if remove_only:
                    expected = prefix + new
                expected += '!'
            elif case in ('apply', 'lost-ack'):
                expected = prefix + new
                if case == 'lost-ack':
                    operation = 'insert' if add_only else 'delete'
                    mutate = getattr(target, operation)

                    def unconfirmed(*args):
                        mutate(*args)
                        return False

                    setattr(target, operation, unconfirmed)

            writes = []
            applied = replace_suffix(target, old, new, lambda: case != 'lost-focus',
                                     writes.append)
            counts[case] += 1
            if (target.value != expected + tail or target.caret() != len(expected)
                    or applied != (case == 'apply') or len(writes) > 1
                    or (case == 'lost-ack' and len(target.deleted) != int(not add_only))):
                failures[case] += 1
                if first is None:
                    first = (trial, case, original, target.value, expected + tail)
        self.assertFalse(failures, (counts, failures, first))


class RepeatedTextTests(unittest.TestCase):
    def editors(self):
        # The next identical word is outside the edit, even when the provider
        # silently replaces the original instead of inserting before it.
        value = 'left akuoakuo right'
        selection = Target()
        selection.value = value
        suffix = SuffixTarget(value)
        suffix.position = 9
        return [(selection, replace_selection, selection.selection()),
                (suffix, replace_suffix, 'akuo')]

    def test_change_during_insert_verification_does_not_delete_the_next_word(self):
        for check_position in (False, True):
            for target, replace, expected in self.editors():
                position = 'caret' if replace is replace_suffix else 'selection_offsets'
                query = position if check_position else 'text'
                with self.subTest(edit=replace.__name__, query=query):
                    self.finish_overwrite_during(target, query)
                    self.assertFalse(replace(target, expected, 'שלום', lambda: True))
                    self.assertEqual(target.deleted, [])
                    self.assertEqual(target.value, 'left שלוםakuo right')

    @staticmethod
    def finish_overwrite_during(target, query):
        read = getattr(target, query)
        def finish_overwrite(*args):
            result = read(*args)
            if target.value == 'left שלוםakuoakuo right':
                # The editor completes its own replacement while returning
                # the previous snapshot. The next word looks identical.
                target.value = 'left שלוםakuo right'
            return result
        setattr(target, query, finish_overwrite)

    def test_overwrite_does_not_delete_the_next_word(self):
        for target, replace, expected in self.editors():
            with self.subTest(edit=replace.__name__):
                def overwrite(start, text):
                    target.value = target.value[:start] + text + target.value[start + 4:]
                    return True
                target.insert = overwrite
                self.assertFalse(replace(target, expected, 'שלום', lambda: True))
                self.assertEqual(target.deleted, [])
                self.assertEqual(target.value, 'left שלוםakuo right')

    def test_false_failure_after_delete_does_not_erase_the_replacement(self):
        for target, replace, expected in self.editors():
            with self.subTest(edit=replace.__name__):
                delete = target.delete
                def misreport(start, end):
                    delete(start, end)
                    return False
                target.delete = misreport
                self.assertFalse(replace(target, expected, 'שלום', lambda: True))
                self.assertEqual(target.value, 'left שלוםakuo right')

    def test_ignored_delete_never_reports_success(self):
        for target, replace, expected in self.editors():
            with self.subTest(edit=replace.__name__):
                target.delete = Mock(return_value=True)
                self.assertFalse(replace(target, expected, 'שלום', lambda: True))


class SuffixTests(unittest.TestCase):
    def test_waits_for_trigger_space_at_the_original_caret(self):
        for typed in [' ', 'x']:
            target = SuffixTarget('left recieve right')
            target.position = len('left recieve')
            def publish(_delay):
                caret = target.caret()
                target.value = target.value[:caret] + typed + target.value[caret:]
                target.position += 1
            with patch('linux_desktop.time.sleep', side_effect=publish):
                applied = replace_suffix(target, 'recieve ', 'receive ', lambda: True)
            self.assertEqual(applied, typed == ' ')
            word = 'receive' if applied else 'recieve'
            self.assertEqual(target.value, 'left ' + word + typed + ' right')

    def test_typing_after_delete_does_not_move_the_caret_back(self):
        target = SuffixTarget('left recieve ')
        delete = target.delete
        def continue_typing(start, end):
            delete(start, end)
            target.value += 'x'
            target.position += 1
            return True
        target.delete = continue_typing
        with patch.object(target, 'set_caret', wraps=target.set_caret) as move:
            self.assertFalse(replace_suffix(target, 'recieve ', 'receive ', lambda: True))
            move.assert_not_called()
        self.assertEqual(target.value, 'left receive x')
        self.assertEqual(target.caret(), len(target.value))

    def test_spelling_and_undo_preserve_suffix_and_surroundings(self):
        for suffix in [' Next', '   next', ' שלום🙂', '']:
            target = SuffixTarget('left recieve' + suffix)
            expected = 'recieve' + suffix
            replacement = 'receive' + suffix
            self.assertTrue(replace_suffix(target, expected, replacement, lambda: True))
            self.assertEqual(target.value, 'left ' + replacement)
            self.assertEqual(target.caret(), len(target.value))
            self.assertTrue(replace_suffix(target, replacement, expected, lambda: True))
            self.assertEqual(target.value, 'left ' + expected)

    def test_only_changed_characters_are_written_and_following_text_stays_put(self):
        for old, new, added, deleted in [
                ('recieve', 'receive', (3, 'e'), (5, 6)),
                ('receive', 'recieve', (3, 'i'), (5, 6)),
                ('akuo', 'שלום', (0, 'שלום'), (4, 8)),
                ('keyb', 'keyboard', (4, 'oard'), None),
                ('keyboard', 'keyb', None, (4, 8)),
                ('keyboad', 'keyboard', (6, 'r'), None),
                ('תודדה', 'תודה', None, (3, 4)),
                ('🙂abc', '🙂axc', (2, 'x'), (3, 4)),
                ('abc', 'abc', None, None)]:
            for suffix in ['', ' ', '   שלום🙂', ' Next word ']:
                with self.subTest(old=old, suffix=suffix):
                    target = SuffixTarget('left ' + old + suffix + '|')
                    target.position -= 1
                    with patch.object(target, 'insert', wraps=target.insert) as insert:
                        self.assertTrue(replace_suffix(target, old + suffix, new + suffix,
                                                       lambda: True))
                        if added:
                            insert.assert_called_once_with(5 + added[0], added[1])
                        else:
                            insert.assert_not_called()
                    self.assertEqual(target.deleted, [] if not deleted else
                                     [(5 + deleted[0], 5 + deleted[1])])
                    self.assertEqual(target.value, 'left ' + new + suffix + '|')
                    self.assertEqual(target.caret(), len(target.value) - 1)

    def test_changed_following_text_after_insert_blocks_deletion(self):
        target = SuffixTarget()
        insert = target.insert

        def change_suffix(start, text):
            insert(start, text)
            target.value = target.value[:-4] + 'Else'
            return True

        target.insert = change_suffix
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: True))
        self.assertEqual(target.deleted, [])
        self.assertEqual(target.value, 'left receieve Else')

    def test_changed_prefix_prevents_deletion_and_rollback(self):
        target = SuffixTarget()
        insert = target.insert

        def change_prefix(start, text):
            insert(start, text)
            target.value = target.value.replace('rec', 'REC')
            return True

        target.insert = change_prefix
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: True))
        self.assertEqual(target.deleted, [])
        self.assertEqual(target.value, 'left RECeieve Next')

    def test_stationary_caret_providers_repair_only_the_verified_final_position(self):
        for old, new in [('keyboad', 'keyboard'), ('keyboard', 'keyboad'),
                         ('recieve', 'receive'), ('akuo', 'שלום🙂')]:
            target = SuffixTarget(old + ' Next')
            target.insert = Target.insert.__get__(target)
            target.delete = Target.delete.__get__(target)
            self.assertTrue(replace_suffix(target, old + ' Next', new + ' Next', lambda: True))
            self.assertEqual(target.value, new + ' Next')
            self.assertEqual(target.caret(), len(target.value))

    def test_middle_of_document_preserves_trailing_text(self):
        target = SuffixTarget('left recieve right')
        target.position = len('left recieve')
        self.assertTrue(replace_suffix(target, 'recieve', 'receive', lambda: True))
        self.assertEqual(target.value, 'left receive right')
        self.assertEqual(target.caret(), len('left receive'))

    def test_focus_lost_during_provider_read_prevents_deletion(self):
        target = SuffixTarget()
        read = target.text
        focused = True

        def slow_read(start, end):
            nonlocal focused
            if target.value != 'left recieve Next':
                focused = False
            return read(start, end)

        target.text = slow_read
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: focused))
        self.assertEqual(target.deleted, [])
        self.assertEqual(target.value, 'left receieve Next')

    def test_selection_changed_during_provider_read_preserves_original(self):
        target = SuffixTarget()
        read = target.text

        def select_during_read(start, end):
            if target.value != 'left recieve Next':
                target.select(0, 4)
            return read(start, end)

        target.text = select_during_read
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: True))
        self.assertEqual(target.value, 'left recieve Next')
        self.assertEqual(target.selection(), (0, 4, 'left'))

    def test_mismatch_selection_and_stale_context_never_edit(self):
        for expected, selected, valid in [('wrong', None, True), ('Next', (0, 1, 'l'), True),
                                           ('Next', None, False), ('', None, True)]:
            target = SuffixTarget()
            target.selected = selected
            before = target.value
            self.assertFalse(replace_suffix(target, expected, 'replacement', lambda: valid))
            self.assertEqual(target.value, before)
            self.assertEqual(target.deleted, [])

    def test_failed_insert_and_failed_delete_preserve_original(self):
        for operation in ['fail_insert', 'fail_delete']:
            target = SuffixTarget()
            before = target.value
            setattr(target, operation, True)
            self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: True))
            self.assertEqual(target.value, before)

    def test_pre_edit_refusal_is_distinct_from_an_attempted_insert(self):
        for expected, begins in [('wrong', []), ('recieve Next', [5])]:
            target = SuffixTarget()
            started = []
            target.fail_insert = True
            self.assertFalse(replace_suffix(target, expected, 'receive Next', lambda: True,
                                            started.append))
            self.assertEqual(started, begins)
            self.assertEqual(target.value, 'left recieve Next')

    def test_input_during_insert_does_not_delete_original_or_new_input(self):
        target = SuffixTarget()
        insert = target.insert
        def type_during_insert(start, text):
            insert(start, text)
            target.value += '!'
            target.position += 1
            return True
        target.insert = type_during_insert
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: True))
        self.assertEqual(target.value, 'left recieve Next!')
        self.assertEqual(target.caret(), len(target.value))


if __name__ == '__main__': unittest.main()
