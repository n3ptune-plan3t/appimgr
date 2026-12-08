use serde::{Deserialize, Serialize};
use std::{env, fs, path::PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct App {
    pub slug: String,
    pub name: String,
    pub path: PathBuf,
    pub desktop: PathBuf,
    pub icon: Option<PathBuf>,
    pub update_info: Option<String>,
    pub sha1: String,
}

#[derive(Serialize, Deserialize, Default)]
pub struct State {
    pub apps: Vec<App>,
}

pub fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").expect("HOME not set"))
}
pub fn xdg_data() -> PathBuf {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/share"))
}
pub fn apps_dir() -> PathBuf {
    home().join("Applications")
}
fn state_file() -> PathBuf {
    xdg_data().join("appimgr/state.json")
}

impl State {
    pub fn load() -> State {
        fs::read_to_string(state_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> std::io::Result<()> {
        let p = state_file();
        fs::create_dir_all(p.parent().unwrap())?;
        let tmp = p.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap())?;
        fs::rename(tmp, p)
    }
    pub fn upsert(&mut self, a: App) {
        match self.apps.iter_mut().find(|x| x.slug == a.slug) {
            Some(x) => *x = a,
            None => self.apps.push(a),
        }
    }
}
