use rustix::fs::{flock, FlockOperation};
use rustix::io::Errno;
use std::collections::{hash_map::Entry, HashMap};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

struct Root {
    path: PathBuf,
    _owner: File,
}

static ROOTS: LazyLock<Mutex<HashMap<PathBuf, Root>>> = LazyLock::new(Mutex::default);

pub(super) fn directory(base: &Path, keep: bool) -> io::Result<PathBuf> {
    let canonical_base = base.canonicalize()?;
    // One namespace per user: another user's lock file is not ours to open.
    let ns = canonical_base.join(format!(
        ".gf2-scratch-{}",
        rustix::process::geteuid().as_raw()
    ));
    fs::create_dir_all(&ns)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(ns.join(".lock"))?;
    flock(&lock, FlockOperation::LockExclusive)?;
    sweep(&ns)?;
    if keep {
        return Ok(base.to_owned());
    }

    let mut roots = ROOTS.lock().unwrap();
    // A base recreated since our root was made no longer holds that root.
    if roots
        .get(&canonical_base)
        .is_some_and(|root| !root.path.join("owner.lock").is_file())
    {
        roots.remove(&canonical_base);
    }
    let root = match roots.entry(canonical_base) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let path = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(ns)?
                .keep();
            let owner = File::create_new(path.join("owner.lock"))?;
            flock(&owner, FlockOperation::LockExclusive)?;
            entry.insert(Root {
                path,
                _owner: owner,
            })
        }
    };
    Ok(root.path.clone())
}

fn sweep(ns: &Path) -> io::Result<()> {
    for entry in fs::read_dir(ns)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"run-")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path();
        match File::options().write(true).open(path.join("owner.lock")) {
            Ok(owner) => match flock(&owner, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => (),
                Err(Errno::WOULDBLOCK) => continue,
                Err(error) => return Err(error.into()),
            },
            // Creation holds the namespace lock, so a missing owner.lock means its creator died.
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        match fs::remove_dir_all(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            result => result?,
        }
    }
    Ok(())
}
