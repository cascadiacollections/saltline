//! Engine-free rules for getting the save file onto disk and back. Brief M6.
//!
//! `save` does the engine side (where `user://` is); this is the part that can
//! be tested headless: the atomic replace, which copy to trust on the way back
//! in, and when a burst of settings changes is worth a write.
//!
//! The save is the leaderboard, and a leaderboard that can be lost to a power
//! cut at the wrong moment is not a record of anything.
//!
//! # The write: temp, fsync, rename, directory fsync
//!
//! [`write_atomic`] is the classic write-then-rename replace. Each step is
//! there for a failure the one before it leaves open:
//!
//! ```text
//! step                          why                          a crash during it leaves
//! 1 write all of it to <temp>   main is never opened for     main untouched; temp torn
//!   (create truncates any old)  writing, so is never torn    or zero-filled
//! 2 fsync <temp> (sync_all)     the data reaches the device  main untouched; temp
//!                               before any rename can be     possibly still torn
//!                               committed ahead of it
//! 3 rename <temp> over main     one swap (atomic on POSIX):  old main or new main,
//!                               a reader sees old or new     each whole
//! 4 fsync the directory         the rename itself reaches    old main or new main,
//!   (Unix only; errors ignored) the device                   each whole; once it
//!                                                            succeeds, the new one
//!
//! Steps 2–4 are [`replace_durable`]. A restore rename (the run, match or
//! draft file put back after it was set aside) is not a new write, but it is
//! the same rename, so it uses that helper too. Without the directory flush
//! a power cut can leave the set-aside name, and the next launch discards it.
//! ```
//!
//! Step 2 is the one most often left out. A journalling filesystem with
//! delayed allocation (ext4) may commit the rename's metadata before the
//! file's data; power lost in between leaves a file of the right length full
//! of zeros, or an empty one. That is what the NUL and `version`-line tests
//! in [`pick`] catch. The run files (`resume`) make the same choice through
//! [`pick_by`], with their own test of a sound copy (`resume::sound`).
//!
//! On Apple platforms both flushes are `F_BARRIERFSYNC`, not the
//! `F_FULLFSYNC` that `sync_all` issues there ([`flush`]). The full flush
//! empties the drive's whole cache and took about 10 ms a save on an iPhone,
//! on the main thread, at every shot that rewrites the run files: a dropped
//! frame or two each time. What steps 2 and 4 need is order, the data before
//! the rename and the rename before anything after it, and a barrier gives
//! that. A power cut can then lose the newest save, but never tear one.
//!
//! # The read: which copy to trust
//!
//! [`pick`] looks at both files and prefers, in order: a *sound* main, a
//! sound temp, a merely *legible* main, a legible temp, and otherwise an
//! empty board. A sound main beats a sound temp even though the temp may be
//! newer: a temp beside a sound main is a write that did not reach step 3,
//! and the old save is the one known to be whole. The temp only wins when
//! main is missing or damaged, as on the very first save.
//!
//! # Platform caveats
//!
//! On Unix `rename` is atomic by POSIX. On Windows `std` calls `MoveFileExW`
//! or `SetFileInformationByHandle`; Microsoft does not document either as
//! atomic, though NTFS journals the rename and in practice a reader sees one
//! file or the other. Windows has no directory fsync through `std`, and `std`
//! does not ask for write-through on the rename, so there step 4 is skipped:
//! a power cut just after the rename may bring back the old save, never a
//! torn one. Where `user://` has no real path at all (`save::on_disk`
//! returns `None`), `save` falls back to Godot's file API, which has no
//! fsync: write-then-rename still keeps main from being torn by a crash of
//! the game, but not by a power cut. That fallback still refuses to rename
//! when the write, the flush, or the close reports an error, or when the
//! temp file is shorter than the text ([`engine_write_committed`]).
//!
//! A save written by a newer build is loaded as an empty board and never
//! written over; that rule is `save_format`'s `from_the_future` flag, and
//! `save::store` enforces it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Replace `main` with `text`, never leaving a half-written file in its place.
///
/// The new contents go to `temp` in full and are flushed to the device
/// ([`flush`]) before `temp` is renamed over `main`. Without the flush a
/// journalling filesystem may commit the rename before the data, and a crash
/// then leaves an empty save where the old one was. On Unix `rename` is
/// atomic by POSIX. On Windows `std` calls `MoveFileExW` or
/// `SetFileInformationByHandle`; Microsoft does not document either as
/// atomic, though NTFS journals the rename and in practice a reader sees one
/// file or the other. On Unix the directory is flushed too, so the rename
/// itself survives; failing that is not worth failing the save over. Windows
/// has no directory flush through `std` (and `std` does not ask for
/// `MOVEFILE_WRITE_THROUGH`), so there a power cut just after the swap may
/// undo it: the old save, never a torn one. See the module docs for what a
/// crash at each step leaves.
pub fn write_atomic(main: &Path, temp: &Path, text: &str) -> io::Result<()> {
    {
        let mut f = File::create(temp)?;
        f.write_all(text.as_bytes())?;
        // Flushed while this handle is still open. `commit_rename` does not
        // flush the file again: a second barrier on every shot is the cost
        // the Apple note above is avoiding.
        flush(&f)?;
    }
    commit_rename(temp, main)
}

/// Move `from` onto `to` so a power cut cannot leave the new name without
/// the bytes, or the old name after the rename was only in memory.
///
/// The file is flushed first ([`flush`]), then [`commit_rename`] renames it
/// and flushes the directory. That is steps 2–4 of [`write_atomic`]. A
/// restore (`run-loading.txt` back to `run.txt`, and the same for a match or
/// a draft) is only a rename, so without this the directory entry can still
/// be the set-aside name after power returns, and the next launch throws the
/// run away. A missing `from` is
/// [`ErrorKind::NotFound`](io::ErrorKind::NotFound) and `to` is left alone.
///
/// The file is opened for write. Windows `FlushFileBuffers` returns access
/// denied on a read-only handle, and it also refuses the rename while that
/// handle is still open, so the handle is closed before [`commit_rename`].
pub fn replace_durable(from: &Path, to: &Path) -> io::Result<()> {
    {
        let f = OpenOptions::new().read(true).write(true).open(from)?;
        flush(&f)?;
    }
    commit_rename(from, to)
}

/// Rename `from` onto `to`, then flush `to`'s directory. The file's data
/// must already have been flushed. Directory flush errors are ignored: the
/// rename has succeeded, and failing the caller over the flush would be
/// worse. Windows has no directory flush through `std`.
fn commit_rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    sync_dir(to);
    Ok(())
}

/// Flush the directory that holds `path`, so a rename into it reaches the
/// device. Unix only; errors are ignored. See [`replace_durable`].
fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Ok(d) = File::open(dir) {
                let _ = flush(&d);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Flush `f` to the device, for [`write_atomic`]: `sync_all`, except on
/// Apple platforms, where that is `F_FULLFSYNC` and this is
/// `F_BARRIERFSYNC` (module docs). A filesystem that refuses the barrier
/// gets `sync_all` after all.
fn flush(f: &File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::ffi::c_int;
        use std::os::fd::AsRawFd;

        /// `<sys/fcntl.h>`: fsync and a write barrier to the drive.
        const F_BARRIERFSYNC: c_int = 85;
        extern "C" {
            fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        }
        // SAFETY: the descriptor is open for as long as `f` is borrowed, and
        // F_BARRIERFSYNC takes no third argument.
        if unsafe { fcntl(f.as_raw_fd(), F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
    }
    f.sync_all()
}

/// Whether a Godot `FileAccess` write may be renamed over the real file.
///
/// `stored` is `store_string`'s result. `flush_err` and `close_err` are
/// `get_error()` after `flush` and after `close`. `close` returns nothing;
/// the error it leaves is what `get_error` reads. `length` is the file's
/// length after the flush, `expected` the UTF-8 length of the text. A short
/// file is not renamed: the temp is deleted and the old save stays.
pub fn engine_write_committed(
    stored: bool,
    flush_err: bool,
    close_err: bool,
    length: u64,
    expected: u64,
) -> bool {
    stored && !flush_err && !close_err && length == expected
}

/// Which copy of the save to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The save itself.
    Main,
    /// The temporary file: the save is missing or damaged, and the game went
    /// down between writing the temporary file and moving it into place, so
    /// it is the best complete copy there is.
    Temp,
    /// Neither: a first launch, or nothing readable. An empty board.
    Empty,
}

/// Choose between the save and its temporary file. `None` is missing or
/// unreadable.
///
/// A copy is *sound* if it has a `version` line and no NUL bytes. NULs are
/// what a crash leaves on a filesystem that committed a file's length but not
/// its data (a zero-filled tail, or nothing but zeros); a save without its
/// header line is torn, or not a save at all. A sound save wins over
/// anything: a leftover temporary file beside it is a write that failed
/// before the rename, the case the temporary file exists to make harmless.
/// Then a sound temporary file.
///
/// Failing both, a copy that is merely *legible* — anything besides NULs and
/// whitespace — still beats an empty board, save first. Files from before the
/// format had a header (`save_format` reads versionless as version 1) land
/// here, and load as they always did.
pub fn pick(main: Option<&str>, temp: Option<&str>) -> Pick {
    pick_by(main, temp, |t| {
        !t.contains('\0')
            && t.lines()
                .any(|l| l.split_whitespace().next() == Some("version"))
    })
}

/// [`pick`]'s order with another file's test of soundness: a sound main, a
/// sound temp, a legible main, a legible temp, or neither. The run files use
/// it with `resume::sound`.
pub fn pick_by(main: Option<&str>, temp: Option<&str>, sound: impl Fn(&str) -> bool) -> Pick {
    let sound = |t: Option<&str>| t.is_some_and(&sound);
    let legible =
        |t: Option<&str>| t.is_some_and(|t| t.chars().any(|c| c != '\0' && !c.is_whitespace()));
    if sound(main) {
        Pick::Main
    } else if sound(temp) {
        Pick::Temp
    } else if legible(main) {
        Pick::Main
    } else if legible(temp) {
        Pick::Temp
    } else {
        Pick::Empty
    }
}

/// What to do with a pair of files at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    /// Read this copy. [`Pick::Empty`] is a first launch, so writing is safe.
    Use(Pick),
    /// A file is present and could not be read, and the other copy is
    /// missing or yields nothing (empty, NULs, whitespace: a torn write).
    /// Do not replace it. `read` reports an I/O error and a byte that
    /// is not UTF-8 the same way it reports a missing file; treating that as
    /// missing lets the next settings change or score overwrite the board.
    Keep,
}

/// [`pick`], plus the case where a file is there and neither copy could be
/// read. `there` is [`crate::save::exists`]: true when the path can be
/// stated, whether or not [`crate::save::read`] returned text.
pub fn guard(main: Option<&str>, main_there: bool, temp: Option<&str>, temp_there: bool) -> Guard {
    keep_unreadable(pick(main, temp), main, main_there, temp, temp_there)
}

/// [`guard`] with another file's test of soundness, as [`pick_by`].
pub fn guard_by(
    main: Option<&str>,
    main_there: bool,
    temp: Option<&str>,
    temp_there: bool,
    sound: impl Fn(&str) -> bool,
) -> Guard {
    keep_unreadable(
        pick_by(main, temp, sound),
        main,
        main_there,
        temp,
        temp_there,
    )
}

/// [`Guard::Keep`] when the pick is an empty board but a file that is there
/// could not be read: the board is only empty because it was not read.
fn keep_unreadable(
    pick: Pick,
    main: Option<&str>,
    main_there: bool,
    temp: Option<&str>,
    temp_there: bool,
) -> Guard {
    let unreadable = (main.is_none() && main_there) || (temp.is_none() && temp_there);
    if pick == Pick::Empty && unreadable {
        Guard::Keep
    } else {
        Guard::Use(pick)
    }
}

/// Quiet time after the last settings change before it is written.
pub const SETTLE: f64 = 0.5;

/// Batches settings writes. Holding a volume button repeats about 28 times a
/// second; writing (and flushing) the whole save on every step is wasted wear
/// on a phone's flash for a value that will change again in 35 ms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Debounce {
    dirty: bool,
    /// Seconds since the last `touch`.
    idle: f64,
}

impl Debounce {
    /// A setting changed.
    pub fn touch(&mut self) {
        self.dirty = true;
        self.idle = 0.0;
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// Advance by one frame. Returns true when the pending change should be
    /// written now: once `SETTLE` seconds pass with no further change, or at
    /// once when the player is no longer on the screen making changes.
    pub fn tick(&mut self, delta: f64, editing: bool) -> bool {
        if !self.dirty {
            return false;
        }
        self.idle += delta;
        if !editing || self.idle >= SETTLE {
            self.dirty = false;
            return true;
        }
        false
    }

    /// Write now, whatever the timer says: pause, focus loss, close. Returns
    /// whether there was anything to write.
    pub fn take(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("salt-line-durable-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_that_is_there_but_unreadable_is_not_replaced() {
        assert_eq!(guard(None, true, None, false), Guard::Keep);
        assert_eq!(guard(None, false, None, true), Guard::Keep);
        assert_eq!(guard(None, true, None, true), Guard::Keep);
        // Nothing on disk: a first launch, and writing is safe.
        assert_eq!(guard(None, false, None, false), Guard::Use(Pick::Empty));
        // The other copy could be read, so it is the recovery, as `pick`.
        assert_eq!(
            guard(None, true, Some("version 2\n"), false),
            Guard::Use(Pick::Temp)
        );
        assert_eq!(
            guard(Some("version 2\n"), true, None, true),
            Guard::Use(Pick::Main)
        );
    }

    #[test]
    fn an_unreadable_main_beside_a_torn_temp_is_not_replaced() {
        // A crash during the temp write leaves it empty or zero-filled. With
        // main unreadable that copy yields nothing either, and an empty
        // board would let the next write replace main.
        for torn in ["", "\0\0\0\0", "  \n"] {
            assert_eq!(guard(None, true, Some(torn), true), Guard::Keep, "{torn:?}");
            assert_eq!(
                guard_by(None, true, Some(torn), true, |t| t.starts_with("run ")),
                Guard::Keep,
                "{torn:?}"
            );
            // And the other way round: an unreadable temp beside a torn main.
            assert_eq!(guard(Some(torn), true, None, true), Guard::Keep, "{torn:?}");
        }
        // Nothing unreadable: a torn copy alone is still an empty board.
        assert_eq!(guard(Some(""), true, None, false), Guard::Use(Pick::Empty));
    }

    #[test]
    fn a_durable_rename_moves_the_bytes_and_leaves_the_old_name_gone() {
        let s = Scratch::new();
        let from = s.0.join("run-loading.txt");
        let to = s.0.join("run.txt");
        fs::write(&to, "previous\n").unwrap();
        fs::write(&from, "resume line\n").unwrap();
        replace_durable(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "resume line\n");
        assert!(!from.exists());
    }

    #[test]
    fn a_durable_rename_of_a_missing_file_keeps_the_destination() {
        let s = Scratch::new();
        let to = s.0.join("run.txt");
        fs::write(&to, "kept\n").unwrap();
        let err = replace_durable(&s.0.join("missing"), &to).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_to_string(&to).unwrap(), "kept\n");
    }

    #[test]
    fn an_engine_write_is_renamed_only_when_it_is_complete() {
        assert!(engine_write_committed(true, false, false, 12, 12));
        assert!(engine_write_committed(true, false, false, 0, 0));
        assert!(!engine_write_committed(false, false, false, 12, 12));
        assert!(!engine_write_committed(true, true, false, 12, 12));
        assert!(!engine_write_committed(true, false, true, 12, 12));
        assert!(!engine_write_committed(true, false, false, 4, 12));
        assert!(!engine_write_committed(true, false, false, 13, 12));
    }

    #[test]
    fn a_write_replaces_the_save_and_leaves_no_temp_behind() {
        let s = Scratch::new();
        let (main, temp) = (s.0.join("save.txt"), s.0.join("save.txt.new"));
        write_atomic(&main, &temp, "first").unwrap();
        write_atomic(&main, &temp, "second").unwrap();
        assert_eq!(fs::read_to_string(&main).unwrap(), "second");
        assert!(!temp.exists());
    }

    #[test]
    fn a_failed_write_leaves_the_old_save_alone() {
        let s = Scratch::new();
        let main = s.0.join("save.txt");
        fs::write(&main, "board").unwrap();
        // The temporary file's directory does not exist, so the write fails
        // before anything touches the save.
        let temp = s.0.join("missing").join("save.txt.new");
        assert!(write_atomic(&main, &temp, "lost").is_err());
        assert_eq!(fs::read_to_string(&main).unwrap(), "board");
    }

    #[rstest]
    #[case::normal(Some("version 2\n"), None, Pick::Main)]
    #[case::stale_temp_ignored(Some("version 2\n"), Some("version 2\nrun 1 2 3 4 0\n"), Pick::Main)]
    #[case::crash_before_rename(None, Some("version 2\n"), Pick::Temp)]
    #[case::emptied_by_a_crash(Some(""), Some("version 2\n"), Pick::Temp)]
    #[case::whitespace_only(Some(" \n"), Some("version 2\n"), Pick::Temp)]
    #[case::zero_filled(Some("\0\0\0\0"), Some("version 2\n"), Pick::Temp)]
    #[case::zero_filled_tail(Some("version 2\nvol\0\0\0"), Some("version 2\n"), Pick::Temp)]
    #[case::headerless_garbage(Some("}{ not a save"), Some("version 2\n"), Pick::Temp)]
    #[case::versionless_legacy_alone(Some("unlocked 1\n"), None, Pick::Main)]
    #[case::torn_main_beats_blank_temp(Some("version 2\nvol\0"), Some(""), Pick::Main)]
    #[case::torn_temp_beats_nothing(None, Some("version 2\nvol\0"), Pick::Temp)]
    #[case::all_zeros_everywhere(Some("\0\0"), Some("\0"), Pick::Empty)]
    #[case::first_launch(None, None, Pick::Empty)]
    #[case::both_empty(Some(""), Some("\n"), Pick::Empty)]
    fn the_right_copy_is_loaded(
        #[case] main: Option<&str>,
        #[case] temp: Option<&str>,
        #[case] want: Pick,
    ) {
        assert_eq!(pick(main, temp), want);
    }

    #[test]
    fn held_volume_writes_once_after_it_settles() {
        let mut d = Debounce::default();
        let mut writes = 0;
        // Two seconds of a held button at 60 fps, a change every frame.
        for _ in 0..120 {
            d.touch();
            writes += d.tick(1.0 / 60.0, true) as u32;
        }
        assert_eq!(writes, 0);
        for _ in 0..60 {
            writes += d.tick(1.0 / 60.0, true) as u32;
        }
        assert_eq!(writes, 1);
        assert!(!d.dirty());
    }

    #[test]
    fn leaving_the_screen_writes_at_once() {
        let mut d = Debounce::default();
        d.touch();
        assert!(!d.tick(0.01, true));
        assert!(d.tick(0.01, false));
        assert!(!d.tick(0.01, false), "written once, not every frame");
    }

    #[test]
    fn take_reports_whether_anything_was_pending() {
        let mut d = Debounce::default();
        assert!(!d.take());
        d.touch();
        assert!(d.take());
        assert!(!d.take());
        assert!(!d.tick(1.0, false));
    }
}
