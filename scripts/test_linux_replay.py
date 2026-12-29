import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

from check_linux_replay import FocusTrial, hypr, on_main


class LinuxReplayTests(unittest.TestCase):
    def test_gtk_failure_reaches_worker(self):
        def failed_edit():
            raise ValueError("GTK field unavailable")

        def schedule(callback):
            # GLib logs an exception from an idle source and removes it.
            try:
                callback()
            except ValueError:
                pass

        with self.assertRaisesRegex(ValueError, "GTK field unavailable"):
            on_main(schedule, failed_edit)

    @unittest.skipUnless(os.name == "posix", "requires a shell fixture")
    def test_stalled_compositor_command_times_out(self):
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / "hyprctl"
            executable.write_text("#!/bin/sh\nexec sleep 4\n")
            executable.chmod(0o755)
            with patch.dict(os.environ, {"PATH": directory + os.pathsep + os.environ["PATH"]}):
                with self.assertRaises(subprocess.TimeoutExpired):
                    hypr("-j", "activewindow")

class FocusTrialTests(unittest.TestCase):
    def test_two_fields_require_real_focus_transfer_and_no_transient_writes(self):
        for event in ['cancel', 'apply', 'no-focus', 'late-write', 'wrong-field',
                      'damaged', 'selection', 'caret']:
            with self.subTest(event=event):
                source, other = Mock(), Mock()
                scheduled = []
                trial = FocusTrial(source, other, 'recieve ', 5,
                                   lambda delay, callback: scheduled.append((delay, callback)))
                first = source.get_buffer()
                second = other.get_buffer()
                for buf in [first, second]:
                    buf.get_text.return_value = 'recieve '
                    buf.get_has_selection.return_value = False
                    buf.get_iter_at_mark.return_value.get_offset.return_value = 8
                trial.arm()
                trial.changed(first)
                trial.changed(first)
                self.assertEqual(scheduled, [(5, trial.move)])
                if event == 'apply':
                    first.get_text.return_value = 'receive '
                    trial.changed(first)
                if event != 'no-focus':
                    scheduled[0][1]()
                if event == 'late-write':
                    trial.changed(first)
                if event == 'wrong-field':
                    second.get_text.return_value = 'receive '
                    trial.other_changed(second)
                    second.get_text.return_value = 'recieve '
                if event == 'damaged':
                    first.get_text.return_value = 'receiev '
                if event == 'selection':
                    second.get_has_selection.return_value = True
                if event == 'caret':
                    first.get_iter_at_mark.return_value.get_offset.return_value = 0
                result = trial.finish(0, 'receive ')
                self.assertEqual(result['passed'], event in ('cancel', 'apply'))
                source.grab_focus.assert_called_once()
