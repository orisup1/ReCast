import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from check_linux_replay import hypr, on_main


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
