//! Encrypted folders of [gocryptfs](https://nuetzlich.net/gocryptfs/): the
//! encrypted directory (often on a network mount) unlocked into a mount
//! point through FUSE, by the `gocryptfs` program of the distribution.
//!
//! Everything here blocks and is meant for a worker thread. Nothing touches
//! a directory without a time limit: under the encrypted directory there is
//! often an sshfs or CIFS mount, and a dead one hangs every access in the
//! kernel. Such a hanging access stays behind in a thread of its own.

use std::fs;
use std::io::{self, Read, Seek, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dc_i18n::{fill, gettext};

use crate::mounts;

/// The program unlocking the folder.
pub const PROGRAM: &str = "gocryptfs";

/// How long an unlocked folder may take to answer before it counts as dead.
const ALIVE: Duration = Duration::from_secs(3);
/// How long the encrypted directory may take to answer (a network mount
/// below it waking up).
const REACHABLE: Duration = Duration::from_secs(5);
/// How long `gocryptfs` may take to unlock (the key derivation is slow on
/// purpose, a network below it slower still).
const UNLOCK: Duration = Duration::from_secs(30);

/// `gocryptfs` exit codes (its `exitcodes` package).
const EXIT_NO_PASSWORD: i32 = 9;
const EXIT_WRONG_PASSWORD: i32 = 12;

/// One encrypted folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    /// The encrypted directory, with `gocryptfs.conf` in it.
    pub cipher_dir: PathBuf,
    /// Where it is unlocked to.
    pub mountpoint: PathBuf,
    /// A file with the password; without it the password is asked for.
    pub keyfile: Option<PathBuf>,
}

/// Why a folder could not be unlocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockError {
    /// The encrypted directory does not answer or is not there (the
    /// computer with it off, not at home): the reason.
    Unavailable(String),
    /// There is no keyfile and no password was given.
    NeedsPassword,
    /// The password (given, or in the keyfile) is wrong.
    WrongPassword,
    /// The program is not installed.
    Missing(&'static str),
    /// Anything else: the reason.
    Failed(String),
}

impl Vault {
    /// Whether it is unlocked now (or a dead unlocking is left behind):
    /// only from the table of mounts, without touching the folder.
    #[must_use]
    pub fn is_unlocked(&self) -> bool {
        mounts::is_mount_point(&self.mountpoint)
    }

    /// Unlocks the folder, `password` when there is no keyfile, and gives
    /// the directory to show. Unlocked already and answering: just that. A
    /// dead unlocking left behind (its program killed, the network below
    /// gone) is unmounted and unlocked again.
    ///
    /// # Errors
    /// Why it could not be unlocked, see [`UnlockError`].
    pub fn unlock(&self, password: Option<&str>) -> Result<PathBuf, UnlockError> {
        if self.is_unlocked() {
            if answers(&self.mountpoint, ALIVE).is_ok_and(|found| found) {
                return Ok(self.mountpoint.clone());
            }
            unmount(&self.mountpoint, true).map_err(UnlockError::Failed)?;
        }
        // A dead network below would hang the program in the kernel.
        let config = self.cipher_dir.join("gocryptfs.conf");
        match answers(&config, REACHABLE) {
            Ok(true) => {}
            Ok(false) => {
                return Err(UnlockError::Unavailable(fill(
                    &gettext("{path} is not an encrypted folder of gocryptfs or is not reachable."),
                    &[("path", &self.cipher_dir.display())],
                )));
            }
            Err(Timeout) => {
                return Err(UnlockError::Unavailable(fill(
                    &gettext("{path} did not answer in time."),
                    &[("path", &self.cipher_dir.display())],
                )));
            }
        }
        if !self.mountpoint.is_dir() {
            fs::create_dir_all(&self.mountpoint).map_err(|err| {
                UnlockError::Failed(fill(
                    &gettext("Cannot create {path}: {reason}"),
                    &[("path", &self.mountpoint.display()), ("reason", &err)],
                ))
            })?;
        }
        let mut command = Command::new(PROGRAM);
        command.arg("-q");
        let secret = match (&self.keyfile, password) {
            (Some(keyfile), _) => {
                command.arg("-passfile").arg(keyfile);
                None
            }
            (None, Some(password)) => Some(password),
            (None, None) => return Err(UnlockError::NeedsPassword),
        };
        command.arg("--").arg(&self.cipher_dir).arg(&self.mountpoint);
        run(command, secret)?;
        if self.is_unlocked() {
            Ok(self.mountpoint.clone())
        } else {
            Err(UnlockError::Failed(fill(
                &gettext("gocryptfs ended without an error, but {path} is not mounted."),
                &[("path", &self.mountpoint.display())],
            )))
        }
    }

    /// Locks the folder again (unmounts it).
    ///
    /// # Errors
    /// The reason, typically that it is in use.
    pub fn lock(&self) -> Result<(), String> {
        if self.is_unlocked() { unmount(&self.mountpoint, false) } else { Ok(()) }
    }
}

/// Runs the program: its output into a file, not a pipe (the program
/// stays in the background serving the folder and would keep a pipe open
/// forever); `secret` on its input without a line end. Killed with all it
/// started after [`UNLOCK`].
fn run(mut command: Command, secret: Option<&str>) -> Result<(), UnlockError> {
    let failed = |err: io::Error| UnlockError::Failed(err.to_string());
    let mut log = tempfile::tempfile().map_err(failed)?;
    command
        .stdin(if secret.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(log.try_clone().map_err(failed)?)
        .stderr(log.try_clone().map_err(failed)?)
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(UnlockError::Missing(PROGRAM)),
        Err(err) => return Err(failed(err)),
    };
    if let (Some(secret), Some(mut stdin)) = (secret, child.stdin.take()) {
        // A program ending early closes its input: its exit code says why.
        let _ = stdin.write_all(secret.as_bytes());
    }
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if started.elapsed() >= UNLOCK {
            kill_group(child.id());
            let _ = child.wait();
            return Err(UnlockError::Unavailable(gettext("gocryptfs did not unlock the folder in time.")));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    match status.code() {
        Some(0) => Ok(()),
        Some(EXIT_WRONG_PASSWORD) => Err(UnlockError::WrongPassword),
        Some(EXIT_NO_PASSWORD) => Err(UnlockError::NeedsPassword),
        code => {
            let mut text = String::new();
            let _ = log.rewind();
            let _ = log.read_to_string(&mut text);
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let code = code.map_or_else(|| format!("signal {}", status.signal().unwrap_or(0)), |code| code.to_string());
            Err(UnlockError::Failed(fill(&gettext("gocryptfs failed ({code}): {output}"), &[("code", &code), ("output", &text)])))
        }
    }
}

fn kill_group(pid: u32) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// `fusermount3 -u` (with `lazy`, `-z`: also a dead mount nobody can
/// reach any more).
fn unmount(path: &Path, lazy: bool) -> Result<(), String> {
    let program = ["fusermount3", "fusermount"].into_iter().find(|program| which(program)).unwrap_or("fusermount3");
    let mut command = Command::new(program);
    command.arg(if lazy { "-uz" } else { "-u" }).arg("--").arg(path);
    let output = command.output().map_err(|err| err.to_string())?;
    if output.status.success() && !mounts::is_mount_point(path) {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(if reason.contains("busy") {
        fill(&gettext("{path} is in use: close the files and directories in it."), &[("path", &path.display())])
    } else {
        fill(&gettext("Cannot unmount {path}: {reason}"), &[("path", &path.display()), ("reason", &reason)])
    })
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// The time limit ran out.
#[derive(Debug)]
struct Timeout;

/// Whether `path` is there, asked in a thread of its own; [`Timeout`] when
/// it does not answer within `limit` (the thread is left to finish).
fn answers(path: &Path, limit: Duration) -> Result<bool, Timeout> {
    let (sender, answer) = mpsc::channel();
    let probe = path.to_owned();
    let spawned = std::thread::Builder::new().name("dc-probe".into()).spawn(move || {
        let _ = sender.send(fs::metadata(&probe).is_ok());
    });
    if spawned.is_err() {
        return Ok(fs::metadata(path).is_ok());
    }
    answer.recv_timeout(limit).map_err(|_| Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_encrypted_directory_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault { cipher_dir: dir.path().join("cipher"), mountpoint: dir.path().join("plain"), keyfile: None };
        assert!(!vault.is_unlocked());
        assert!(matches!(vault.unlock(Some("x")), Err(UnlockError::Unavailable(_))));
        assert!(!dir.path().join("plain").exists());
        assert_eq!(vault.lock(), Ok(()));
    }

    #[test]
    fn without_a_keyfile_the_password_is_needed() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("cipher")).unwrap();
        fs::write(dir.path().join("cipher/gocryptfs.conf"), "{}").unwrap();
        let vault = Vault { cipher_dir: dir.path().join("cipher"), mountpoint: dir.path().join("plain"), keyfile: None };
        assert_eq!(vault.unlock(None), Err(UnlockError::NeedsPassword));
    }

    /// A real folder, where gocryptfs and FUSE are there (not on CI).
    #[test]
    fn unlocks_and_locks_a_real_folder() {
        if !which(PROGRAM) || !Path::new("/dev/fuse").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (cipher, plain, keyfile) = (dir.path().join("cipher"), dir.path().join("plain"), dir.path().join("key"));
        fs::create_dir(&cipher).unwrap();
        fs::write(&keyfile, "secret").unwrap();
        let init = Command::new(PROGRAM).args(["-init", "-q", "-scryptn", "10", "-passfile"]).arg(&keyfile).arg(&cipher).output().unwrap();
        assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

        let asking = Vault { cipher_dir: cipher.clone(), mountpoint: plain.clone(), keyfile: None };
        assert_eq!(asking.unlock(None), Err(UnlockError::NeedsPassword));
        assert_eq!(asking.unlock(Some("wrong")), Err(UnlockError::WrongPassword));
        assert!(!asking.is_unlocked());
        // The mount point is made when missing.
        assert_eq!(asking.unlock(Some("secret")), Ok(plain.clone()));
        assert!(asking.is_unlocked());
        fs::write(plain.join("a.txt"), "hello").unwrap();
        // Unlocked already: just the directory.
        assert_eq!(asking.unlock(None), Ok(plain.clone()));
        asking.lock().unwrap();
        assert!(!asking.is_unlocked());
        assert!(!plain.join("a.txt").exists());

        let with_key = Vault { keyfile: Some(keyfile.clone()), ..asking.clone() };
        assert_eq!(with_key.unlock(None), Ok(plain.clone()));
        assert_eq!(fs::read_to_string(plain.join("a.txt")).unwrap(), "hello");
        // Its program killed: a dead mount left behind, cleaned and unlocked again.
        kill_serving(&plain);
        assert!(with_key.is_unlocked());
        assert_eq!(with_key.unlock(None), Ok(plain.clone()));
        assert_eq!(fs::read_to_string(plain.join("a.txt")).unwrap(), "hello");
        with_key.lock().unwrap();
        fs::write(&keyfile, "other").unwrap();
        assert_eq!(with_key.unlock(None), Err(UnlockError::WrongPassword));
    }

    /// Kills the gocryptfs serving `mountpoint`, found by its command line.
    fn kill_serving(mountpoint: &Path) {
        let wanted = mountpoint.as_os_str().as_encoded_bytes();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let Ok(line) = fs::read(entry.path().join("cmdline")) else { continue };
            let mut args = line.split(|byte| *byte == 0);
            let is_it = args.next().is_some_and(|program| program.ends_with(PROGRAM.as_bytes())) && args.any(|arg| arg == wanted);
            if let (true, Some(pid)) = (is_it, entry.file_name().to_str().and_then(|pid| pid.parse::<i32>().ok())) {
                let pid = rustix::process::Pid::from_raw(pid).unwrap();
                rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
                std::thread::sleep(Duration::from_millis(200));
                return;
            }
        }
        panic!("no gocryptfs serving {}", mountpoint.display());
    }

    #[test]
    fn answers_in_time() {
        assert!(answers(Path::new("/"), ALIVE).unwrap());
        assert!(!answers(Path::new("/does/not/exist"), ALIVE).unwrap());
    }
}
