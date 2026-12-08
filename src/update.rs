use crate::{
    appimage::{self, e},
    state::*,
};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader},
    process::Command,
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct Remote {
    pub sha1: String,
    pub url: String,
    pub zsync_url: String,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent("appimgr/0.1")
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob(&p[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => glob(&p[1..], &s[1..]),
        _ => false,
    }
}

fn has(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map_or(false, |p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

fn gh_zsync(user: &str, repo: &str, tag: &str, pat: &str) -> Result<String, String> {
    let url = if tag == "latest" {
        format!("https://api.github.com/repos/{user}/{repo}/releases/latest")
    } else {
        format!("https://api.github.com/repos/{user}/{repo}/releases/tags/{tag}")
    };
    let mut req = agent().get(&url).set("Accept", "application/vnd.github+json");
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    let v: serde_json::Value = serde_json::from_reader(req.call().map_err(e)?.into_reader()).map_err(e)?;
    v["assets"]
        .as_array()
        .ok_or("release has no assets")?
        .iter()
        .find_map(|a| {
            let n = a["name"].as_str()?;
            if glob(pat.as_bytes(), n.as_bytes()) {
                a["browser_download_url"].as_str().map(String::from)
            } else {
                None
            }
        })
        .ok_or_else(|| "no release asset matches the update pattern".to_string())
}

fn zsync_url(info: &str) -> Result<String, String> {
    let p: Vec<&str> = info.split('|').collect();
    match p.as_slice() {
        ["zsync", url] => Ok(url.to_string()),
        ["gh-releases-zsync", user, repo, tag, pat] => gh_zsync(user, repo, tag, pat),
        _ => Err(format!("unsupported update info: {info}")),
    }
}

fn fetch_header(zurl: &str) -> Result<Remote, String> {
    let resp = agent().get(zurl).call().map_err(e)?;
    let mut r = BufReader::new(resp.into_reader());
    let (mut sha, mut url) = (None, None);
    for _ in 0..64 {
        let mut line = String::new();
        if r.read_line(&mut line).map_err(e)? == 0 {
            break;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            match k.trim() {
                "SHA-1" => sha = Some(v.trim().to_lowercase()),
                "URL" => url = Some(v.trim().to_string()),
                _ => {}
            }
        }
    }
    let sha1 = sha.ok_or("zsync file has no SHA-1")?;
    let base = zurl.rsplit_once('/').map(|x| x.0).unwrap_or("");
    let url = match url {
        Some(u) if u.contains("://") => u,
        Some(u) => format!("{base}/{u}"),
        None => zurl.trim_end_matches(".zsync").to_string(),
    };
    Ok(Remote { sha1, url, zsync_url: zurl.to_string() })
}

/// Ok(None) = up to date, Ok(Some) = newer build available.
pub fn check(app: &App) -> Result<Option<Remote>, String> {
    let info = app.update_info.as_ref().ok_or("no update info")?;
    let r = fetch_header(&zsync_url(info)?)?;
    Ok(if r.sha1 == app.sha1 { None } else { Some(r) })
}

pub fn apply(app: &App, r: &Remote) -> Result<App, String> {
    let tmp = app.path.with_extension("AppImage.new");
    let mut ok = false;
    if has("zsync") {
        ok = Command::new("zsync")
            .args(["-q", "-i"])
            .arg(&app.path)
            .arg("-o")
            .arg(&tmp)
            .arg(&r.zsync_url)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }
    if !ok || appimage::sha1_file(&tmp).ok().as_deref() != Some(r.sha1.as_str()) {
        let resp = agent().get(&r.url).call().map_err(e)?;
        let mut out = File::create(&tmp).map_err(e)?;
        io::copy(&mut resp.into_reader(), &mut out).map_err(e)?;
    }
    let got = appimage::sha1_file(&tmp)?;
    if got != r.sha1 {
        let _ = fs::remove_file(&tmp);
        return Err("checksum mismatch, update discarded".into());
    }
    appimage::make_exec(&tmp)?;
    fs::rename(&tmp, &app.path).map_err(e)?; // atomic; fine even if the app is running
    match appimage::inspect(&app.path) {
        Ok(meta) => appimage::integrate(&app.path, &app.slug, &meta),
        Err(_) => {
            let mut a = app.clone();
            a.sha1 = got;
            let mut st = State::load();
            st.upsert(a.clone());
            st.save().map_err(e)?;
            Ok(a)
        }
    }
}

pub fn update_all(only: Option<&str>) -> Vec<(String, Result<bool, String>)> {
    State::load()
        .apps
        .iter()
        .filter(|a| only.map_or(true, |o| a.slug == o))
        .filter(|a| a.update_info.is_some())
        .map(|a| {
            let r = check(a).and_then(|o| match o {
                Some(rem) => apply(a, &rem).map(|_| true),
                None => Ok(false),
            });
            (a.name.clone(), r)
        })
        .collect()
}
