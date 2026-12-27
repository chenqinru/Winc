use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Preferences {
    pub manual: BTreeSet<PathBuf>,
    pub hidden: BTreeSet<PathBuf>,
    pub messages: Vec<String>,
    pub directory_tree: bool,
}

fn file() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("WINC_SVN_STATE_DIR") {
        return Some(PathBuf::from(dir).join("repositories.json"));
    }
    if cfg!(windows) {
        let executable = std::env::current_exe().ok()?;
        if let Some(install) = executable.ancestors().nth(3)
            && install.join("data").is_dir()
            && !install.join("winc-installation").exists()
        {
            return Some(install.join("data/winc-svn/repositories.json"));
        }
    }
    let home = std::env::home_dir()?;
    let config = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
    };
    Some(config.join("winc-svn/repositories.json"))
}

fn contents(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

impl Preferences {
    pub fn load(scope: &str) -> Self {
        let Some(file) = file() else {
            return Self::default();
        };
        let data = contents(&file);
        let saved = &data[scope];
        let strings = |key: &str| -> Vec<String> {
            saved[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        Self {
            manual: strings("manual").into_iter().map(PathBuf::from).collect(),
            hidden: strings("hidden").into_iter().map(PathBuf::from).collect(),
            messages: strings("messages"),
            directory_tree: saved["directoryTree"] == true,
        }
    }

    pub fn save(&self, scope: &str) -> io::Result<()> {
        let path =
            file().ok_or_else(|| io::Error::other("SVN preferences folder is unavailable"))?;
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("repositories.lock"))?;
        lock.lock()?;
        let mut data = contents(&path);
        data[scope] = json!({"manual":self.manual,"hidden":self.hidden,"messages":self.messages,
            "directoryTree":self.directory_tree});
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut temp, &data)?;
        temp.flush()?;
        temp.persist(path)?;
        lock.unlock()
    }
}
