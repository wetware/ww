//! Bounded command history persisted locally for the invoking Unix user.
//!
//! Only submitted source text is stored, as a JSON array of the newest
//! entries at `~/.ww/shell-history` with user-private permissions. The file
//! is a convenience: read and write failures are ignored so persistence can
//! never break a shell session. The interactive client owns this store; the
//! shell Cell keeps no command history.
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;

/// Bound on retained entries and on total retained source bytes.
pub(super) const HISTORY_ENTRIES: usize = 32;
const HISTORY_BYTES: usize = 1 << 20;
/// Cap on how much of a history file is read, independent of file size.
const FILE_READ_LIMIT: u64 = 8 << 20;

#[derive(Default)]
pub(super) struct History {
    path: Option<PathBuf>,
    entries: VecDeque<String>,
}

impl History {
    /// Load the invoking user's bounded history. A missing, unreadable or
    /// malformed file yields an empty history.
    pub(super) fn open_default() -> Self {
        match dirs::home_dir() {
            Some(home) => Self::open(home.join(".ww").join("shell-history")),
            None => Self::default(),
        }
    }

    /// Load from an explicit path, for tests and qualification.
    pub(super) fn open(path: PathBuf) -> Self {
        let mut history = Self {
            path: Some(path),
            entries: VecDeque::new(),
        };
        history.load();
        history
    }

    pub(super) fn entries(&self) -> &VecDeque<String> {
        &self.entries
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn get(&self, index: usize) -> Option<&String> {
        self.entries.get(index)
    }

    /// Record one submitted source text and persist the bounded history.
    pub(super) fn remember(&mut self, text: String) {
        self.push(text);
        self.save();
    }

    fn push(&mut self, text: String) {
        if self.entries.len() == HISTORY_ENTRIES {
            self.entries.pop_back();
        }
        self.entries.push_front(text);
        let mut bytes = 0;
        self.entries.retain(|entry| {
            bytes += entry.len();
            bytes <= HISTORY_BYTES
        });
    }

    fn load(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        let Ok(file) = std::fs::File::open(path) else {
            return;
        };
        let mut data = Vec::new();
        if file.take(FILE_READ_LIMIT).read_to_end(&mut data).is_err() {
            return;
        }
        let Ok(entries) = serde_json::from_slice::<Vec<String>>(&data) else {
            return;
        };
        let mut bytes = 0;
        for entry in entries {
            if self.entries.len() == HISTORY_ENTRIES {
                break;
            }
            bytes += entry.len();
            if bytes > HISTORY_BYTES {
                break;
            }
            self.entries.push_back(entry);
        }
    }

    /// Write the bounded history atomically through a user-private temporary
    /// file. Failures are ignored.
    fn save(&self) {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let Some(path) = &self.path else {
            return;
        };
        let Some(dir) = path.parent() else {
            return;
        };
        if !dir.exists() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let Ok(bytes) = serde_json::to_vec(&self.entries.iter().collect::<Vec<_>>()) else {
            return;
        };
        let tmp = dir.join(format!("shell-history.tmp.{}", std::process::id()));
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
        else {
            return;
        };
        if file.write_all(&bytes).is_ok() && std::fs::rename(&tmp, path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }
}
