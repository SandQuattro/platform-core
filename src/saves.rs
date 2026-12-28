//! The file in which a game keeps what the player has reached.
//!
//! It is JSON. A new file takes the place of the old one only when it is complete, and
//! one that cannot be read is set aside and not lost.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use bevy::log::warn;

use crate::json::{JsonValue, parse_json};

/// Where the user keeps the data of programs, in the home folder.
const DATA_FOLDER: &str = if cfg!(target_os = "macos") {
    "Library/Application Support"
} else {
    ".local/share"
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFile(PathBuf);

impl SaveFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// A file of a game among the data of the user. `None` if there is no home folder.
    pub fn of_user(game: &str, name: &str) -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        Some(Self(home.join(DATA_FOLDER).join(game).join(name)))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn exists(&self) -> bool {
        self.0.is_file()
    }

    pub fn write(&self, value: &JsonValue) -> io::Result<()> {
        if let Some(folder) = self.0.parent() {
            fs::create_dir_all(folder)?;
        }
        let new = self.beside("new");
        let mut file = File::create(&new)?;
        file.write_all(value.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(new, &self.0)
    }

    /// `None` if there is no file. A broken one is set aside.
    pub fn read(&self) -> Option<JsonValue> {
        let value = match fs::read_to_string(&self.0) {
            Ok(text) => parse_json(&text).map_err(|err| err.to_string()),
            Err(err) if err.kind() == ErrorKind::NotFound => return None,
            Err(err) => Err(err.to_string()),
        };
        value.map_err(|err| self.set_aside(&err)).ok()
    }

    /// Renames a file that the game cannot use, so that the next one does not overwrite it.
    pub fn set_aside(&self, reason: &str) {
        let aside = self.beside("bak");
        match fs::rename(&self.0, &aside) {
            Ok(()) => warn!(
                "{}: {reason}; it is now {}",
                self.0.display(),
                aside.display()
            ),
            Err(err) => warn!("{}: {reason}; it stays there: {err}", self.0.display()),
        }
    }

    /// The same path with one more ending.
    fn beside(&self, ending: &str) -> PathBuf {
        let mut path = self.0.clone().into_os_string();
        path.push(".");
        path.push(ending);
        path.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file in a folder that does not exist yet.
    struct Scene(PathBuf, SaveFile);

    impl Scene {
        fn new(name: &str) -> Self {
            let folder = format!("platformer-core-{}-{name}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            let file = SaveFile::new(folder.join("of a game").join("save.json"));
            Self(folder, file)
        }
    }

    impl Drop for Scene {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_last_value_is_read_back() {
        let scene = Scene::new("saves-last");
        let file = &scene.1;
        assert!(!file.exists() && file.read().is_none());
        for number in [1_usize, 2] {
            let value = JsonValue::object([("number", number.into())]);
            file.write(&value).unwrap();
            assert!(file.exists());
            assert_eq!(file.read(), Some(value));
        }
        let folder = file.path().parent().unwrap();
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    }

    #[test]
    fn a_broken_file_is_set_aside() {
        let scene = Scene::new("saves-broken");
        let file = &scene.1;
        file.write(&JsonValue::Null).unwrap();
        for broken in [&b"{\"number\": 1"[..], b"", b"\xff\xfe"] {
            fs::write(file.path(), broken).unwrap();
            assert_eq!(file.read(), None);
            assert!(!file.exists());
            assert_eq!(fs::read(file.beside("bak")).unwrap(), broken);
        }
    }

    #[test]
    fn an_old_file_stays_when_the_new_one_cannot_be_written() {
        let scene = Scene::new("saves-stays");
        let file = &scene.1;
        file.write(&true.into()).unwrap();
        // A folder is in the way of the new file.
        fs::create_dir(file.beside("new")).unwrap();
        assert!(file.write(&false.into()).is_err());
        assert_eq!(file.read(), Some(true.into()));
    }

    #[test]
    fn the_file_of_the_user_lies_in_a_folder_of_the_game() {
        let file = SaveFile::of_user("some-game", "save.json").unwrap();
        assert!(file.path().ends_with("some-game/save.json"));
        assert!(file.path().to_string_lossy().contains(DATA_FOLDER));
    }
}
