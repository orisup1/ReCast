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
        self.assertIsNone(replacement_target(lambda: next(changes), lambda: None))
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
            if 'receive' in target.value:
                focused = False
            return read(start, end)

        target.text = slow_read
        self.assertFalse(replace_suffix(target, 'recieve Next', 'receive Next', lambda: focused))
        self.assertEqual(target.deleted, [])
        self.assertIn('recieve Next', target.value)

    def test_selection_changed_during_provider_read_preserves_original(self):
        target = SuffixTarget()
        read = target.text

        def select_during_read(start, end):
            if 'receive' in target.value:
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
        for expected, begins in [('wrong', []), ('recieve Next', [True])]:
            target = SuffixTarget()
            started = []
            target.fail_insert = True
            self.assertFalse(replace_suffix(target, expected, 'receive Next', lambda: True,
                                            lambda: started.append(True)))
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
