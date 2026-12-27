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
    pub log_directory_tree: Option<bool>,
    pub export_directory: Option<PathBuf>,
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

fn update(edit: impl FnOnce(&mut Value)) -> io::Result<Value> {
    let path = file().ok_or_else(|| io::Error::other("SVN preferences folder is unavailable"))?;
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("repositories.lock"))?;
    lock.lock()?;
    let mut data = contents(&path);
    edit(&mut data);
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, &data)?;
    temp.flush()?;
    temp.persist(path)?;
    lock.unlock()?;
    Ok(data)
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
            directory_tree: data["_global"]["directoryTree"] == true,
            log_directory_tree: data["_global"]["logDirectoryTree"].as_bool(),
            export_directory: data["_global"]["exportDirectory"]
                .as_str()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        }
    }

    pub fn save(&self, scope: &str) -> io::Result<()> {
        update(|data| {
            let saved = &mut data[scope];
            if !saved.is_object() {
                *saved = json!({});
            }
            saved["manual"] = json!(self.manual);
            saved["hidden"] = json!(self.hidden);
            saved["messages"] = json!(self.messages);
        })
        .map(|_| ())
    }

    pub fn log_tree(&self) -> bool {
        self.log_directory_tree.unwrap_or(self.directory_tree)
    }

    pub fn toggle_directory_tree(&mut self) -> io::Result<()> {
        self.save_layout("directoryTree", !self.directory_tree)
    }

    pub fn toggle_log_directory_tree(&mut self) -> io::Result<()> {
        self.save_layout("logDirectoryTree", !self.log_tree())
    }

    pub fn save_export_directory(&mut self, directory: &Path) -> io::Result<()> {
        self.export_directory = Some(directory.to_path_buf());
        update(|data| {
            let global = &mut data["_global"];
            if !global.is_object() {
                *global = json!({});
            }
            global["exportDirectory"] = json!(directory);
        })
        .map(|_| ())
    }

    fn save_layout(&mut self, key: &str, value: bool) -> io::Result<()> {
        // Each window writes only the preference it changed under the shared lock.
        let data = update(|data| {
            let global = &mut data["_global"];
            if !global.is_object() {
                *global = json!({});
            }
            global[key] = Value::Bool(value);
        })?;
        self.directory_tree = data["_global"]["directoryTree"] == true;
        self.log_directory_tree = data["_global"]["logDirectoryTree"].as_bool();
        Ok(())
    }
}
