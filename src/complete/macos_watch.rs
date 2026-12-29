//! macOS word-list notifications. Directory events catch atomic replacements,
//! while file events catch writes that preserve the directory entry.
use super::{watch_crosses_symlink, WATCHED};
use nix::sys::event::{EventFilter, EventFlag, FilterFlag, KEvent, Kqueue};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

struct Watch {
    queue: Kqueue,
    files: Vec<File>,
}

impl Watch {
    fn open(dir: &Path) -> io::Result<Self> {
        // Register the directory first. A rename during registration will
        // already be pending when we start waiting after the snapshot.
        let mut watch = Self {
            queue: Kqueue::new()?,
            files: Vec::with_capacity(WATCHED.len() + 1),
        };
        watch.add(dir)?;
        for name in WATCHED {
            match watch.add(&dir.join(name)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        Ok(watch)
    }

    fn add(&mut self, path: &Path) -> io::Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_EVTONLY | nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)?;
        let event = KEvent::new(
            file.as_raw_fd() as usize,
            EventFilter::EVFILT_VNODE,
            EventFlag::EV_ADD | EventFlag::EV_CLEAR,
            FilterFlag::NOTE_WRITE
                | FilterFlag::NOTE_ATTRIB
                | FilterFlag::NOTE_DELETE
                | FilterFlag::NOTE_RENAME
                | FilterFlag::NOTE_REVOKE,
            0,
            0,
        );
        self.queue.kevent(&[event], &mut [], None)?;
        self.files.push(file);
        Ok(())
    }

    fn changed(&self, timeout: Option<Duration>) -> io::Result<bool> {
        let mut events = [KEvent::new(
            0,
            EventFilter::EVFILT_VNODE,
            EventFlag::empty(),
            FilterFlag::empty(),
            0,
            0,
        )];
        let timeout = timeout.map(|d| nix::libc::timespec {
            tv_sec: d.as_secs() as _,
            tv_nsec: d.subsec_nanos() as _,
        });
        let count = self.queue.kevent(&[], &mut events, timeout)?;
        if count != 0 && events[0].flags().contains(EventFlag::EV_ERROR) {
            return Err(io::Error::other("Word list watch failed"));
        }
        Ok(count != 0)
    }
}

pub(super) fn run(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut last = None;
    loop {
        if watch_crosses_symlink(dir) {
            return Ok(());
        }
        let watch = Watch::open(dir)?;
        last = Some(super::poll_once(last));
        watch.changed(None)?;
        // Coalesce editor save bursts, then reopen every descriptor before
        // comparing stamps. Polling takes over if registration fails.
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[test]
fn native_watch_handles_create_in_place_rename_delete_and_symlinks() {
    let dir = std::env::temp_dir().join(format!("recast-kqueue-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(WATCHED[0]);
    let verify = |change: &dyn Fn()| {
        let watch = Watch::open(&dir).unwrap();
        assert!(!watch.changed(Some(Duration::ZERO)).unwrap());
        change();
        assert!(watch.changed(Some(Duration::from_secs(2))).unwrap());
    };
    verify(&|| std::fs::write(&path, "first").unwrap());
    verify(&|| std::fs::write(&path, "other").unwrap());
    let temp = dir.join("temp");
    std::fs::write(&temp, "saved").unwrap();
    verify(&|| std::fs::rename(&temp, &path).unwrap());
    verify(&|| std::fs::remove_file(&path).unwrap());
    std::os::unix::fs::symlink(&temp, &path).unwrap();
    assert!(Watch::open(&dir).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
