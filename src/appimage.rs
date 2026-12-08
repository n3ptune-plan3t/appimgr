use crate::state::*;
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

pub fn e<E: ToString>(x: E) -> String {
    x.to_string()
}

#[derive(Clone)]
pub struct Meta {
    pub name: String,
    pub version: Option<String>,
    pub desktop: String,
    pub icon: Option<(Vec<u8>, bool)>, // (bytes, is_svg)
    pub update_info: Option<String>,
}

pub fn make_exec(p: &Path) -> Result<(), String> {
    let mut perm = fs::metadata(p).map_err(e)?.permissions();
    perm.set_mode(perm.mode() | 0o111);
    fs::set_permissions(p, perm).map_err(e)
}

pub fn sha1_file(p: &Path) -> Result<String, String> {
    use sha1::{Digest, Sha1};
    let mut f = File::open(p).map_err(e)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(e)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Read the `.upd_info` section from the AppImage's ELF runtime (ELF64 LE only).
pub fn update_info(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut h = [0u8; 64];
    f.read_exact(&mut h).ok()?;
    if &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return None;
    }
    let shoff = u64::from_le_bytes(h[0x28..0x30].try_into().ok()?);
    let shentsize = u16::from_le_bytes(h[0x3A..0x3C].try_into().ok()?) as u64;
    let shnum = u16::from_le_bytes(h[0x3C..0x3E].try_into().ok()?) as u64;
    let shstrndx = u16::from_le_bytes(h[0x3E..0x40].try_into().ok()?) as u64;
    if shoff == 0 || shnum == 0 || shentsize < 64 {
        return None;
    }
    let read_sh = |f: &mut File, i: u64| -> Option<(u32, u64, u64)> {
        let mut b = [0u8; 64];
        f.seek(SeekFrom::Start(shoff + i * shentsize)).ok()?;
        f.read_exact(&mut b).ok()?;
        Some((
            u32::from_le_bytes(b[0..4].try_into().ok()?),
            u64::from_le_bytes(b[24..32].try_into().ok()?),
            u64::from_le_bytes(b[32..40].try_into().ok()?),
        ))
    };
    let (_, stroff, strsz) = read_sh(&mut f, shstrndx)?;
    if strsz > (1 << 20) {
        return None;
    }
    let mut strtab = vec![0u8; strsz as usize];
    f.seek(SeekFrom::Start(stroff)).ok()?;
    f.read_exact(&mut strtab).ok()?;
    for i in 0..shnum {
        let (name, off, size) = read_sh(&mut f, i)?;
        let n = strtab.get(name as usize..)?;
        let end = n.iter().position(|&c| c == 0).unwrap_or(n.len());
        if &n[..end] == b".upd_info" {
            if size > 4096 {
                return None;
            }
            let mut d = vec![0u8; size as usize];
            f.seek(SeekFrom::Start(off)).ok()?;
            f.read_exact(&mut d).ok()?;
            let z = d.iter().position(|&c| c == 0).unwrap_or(d.len());
            let s = String::from_utf8_lossy(&d[..z]).trim().to_string();
            return if s.is_empty() { None } else { Some(s) };
        }
    }
    None
}

fn extract(path: &Path, dir: &Path, pat: &str) -> bool {
    Command::new(path)
        .arg("--appimage-extract")
        .arg(pat)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Pull name / desktop file / icon out of the AppImage (needs the exec bit; we set it).
pub fn inspect(path: &Path) -> Result<Meta, String> {
    let path = fs::canonicalize(path).map_err(e)?;
    make_exec(&path)?;
    let tmp = std::env::temp_dir().join(format!("appimgr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(e)?;
    let res = inspect_in(&path, &tmp);
    let _ = fs::remove_dir_all(&tmp);
    res
}

fn inspect_in(path: &Path, tmp: &Path) -> Result<Meta, String> {
    if !extract(path, tmp, "*.desktop") {
        return Err("could not read this AppImage (type-2 only)".into());
    }
    let root = tmp.join("squashfs-root");
    let df = fs::read_dir(&root)
        .map_err(e)?
        .flatten()
        .map(|d| d.path())
        .find(|p| p.extension().and_then(|x| x.to_str()) == Some("desktop"))
        .ok_or("no .desktop file inside the AppImage")?;
    let desktop = fs::read_to_string(&df).map_err(e)?;
    let get = |k: &str| -> Option<String> {
        desktop
            .lines()
            .find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
    };
    let icon_name = get("Icon=").unwrap_or_default();
    let mut icon = None;
    if !icon_name.is_empty() && !icon_name.contains('/') {
        let cands = [format!("{icon_name}.png"), format!("{icon_name}.svg"), ".DirIcon".to_string()];
        for c in &cands {
            extract(path, tmp, c);
        }
        for c in &cands {
            if let Ok(b) = fs::read(root.join(c)) {
                let svg = b.windows(4).take(600).any(|w| w == b"<svg");
                icon = Some((b, svg));
                break;
            }
        }
    }
    Ok(Meta {
        name: get("Name=").unwrap_or_else(|| "AppImage".into()),
        version: get("X-AppImage-Version="),
        desktop,
        icon,
        update_info: update_info(path),
    })
}

pub fn slugify(s: &str) -> String {
    let mut o = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            o.push(c);
        } else if !o.is_empty() && !o.ends_with('-') {
            o.push('-');
        }
    }
    let o = o.trim_end_matches('-').to_string();
    if o.is_empty() { "app".into() } else { o }
}

fn rewrite_desktop(orig: &str, exe: &Path, icon: &str) -> String {
    // slug-based path => no special chars; quoting handles spaces in $HOME
    let exe_q = format!("\"{}\"", exe.display());
    let mut out = String::new();
    let mut in_main = false;
    for line in orig.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            in_main = t.starts_with("[Desktop Entry]");
            out.push_str(line);
            out.push('\n');
            if in_main {
                out.push_str(&format!(
                    "Icon={icon}\nTryExec={}\nX-AppImage-Managed=true\n",
                    exe.display()
                ));
            }
            continue;
        }
        if t.starts_with("TryExec=") || t.starts_with("X-AppImage-Integrate") {
            continue;
        }
        if t.starts_with("Icon=") {
            if !in_main {
                out.push_str(&format!("Icon={icon}\n"));
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("Exec=") {
            let args = rest
                .trim_start()
                .split_once(char::is_whitespace)
                .map(|(_, a)| a.trim())
                .unwrap_or("");
            out.push_str(&format!("Exec={exe_q} {args}\n"));
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Write icon + .desktop and record the app in state. Also used to refresh after updates.
pub fn integrate(dest: &Path, slug: &str, meta: &Meta) -> Result<App, String> {
    let sha1 = sha1_file(dest)?;
    let icon_path = match &meta.icon {
        Some((b, svg)) => {
            let p = xdg_data().join(format!("appimgr/icons/{slug}.{}", if *svg { "svg" } else { "png" }));
            fs::create_dir_all(p.parent().unwrap()).map_err(e)?;
            fs::write(&p, b).map_err(e)?;
            Some(p)
        }
        None => None,
    };
    let icon_val = icon_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "application-x-executable".into());
    let dir = xdg_data().join("applications");
    fs::create_dir_all(&dir).map_err(e)?;
    let df = dir.join(format!("appimgr-{slug}.desktop"));
    fs::write(&df, rewrite_desktop(&meta.desktop, dest, &icon_val)).map_err(e)?;
    let _ = Command::new("update-desktop-database")
        .arg(&dir)
        .stderr(Stdio::null())
        .status();
    let app = App {
        slug: slug.into(),
        name: meta.name.clone(),
        path: dest.into(),
        desktop: df,
        icon: icon_path,
        update_info: meta.update_info.clone(),
        sha1,
    };
    let mut st = State::load();
    st.upsert(app.clone());
    st.save().map_err(e)?;
    Ok(app)
}

pub fn install(src: &Path, meta: &Meta) -> Result<App, String> {
    let slug = slugify(&meta.name);
    let dir = apps_dir();
    fs::create_dir_all(&dir).map_err(e)?;
    let dest = dir.join(format!("{slug}.AppImage"));
    if fs::canonicalize(src).ok() != fs::canonicalize(&dest).ok() {
        let tmp = dir.join(format!("{slug}.AppImage.part"));
        fs::copy(src, &tmp).map_err(e)?;
        make_exec(&tmp)?;
        fs::rename(&tmp, &dest).map_err(e)?;
    }
    make_exec(&dest)?;
    integrate(&dest, &slug, meta)
}

pub fn remove(app: &App) {
    let _ = fs::remove_file(&app.path);
    let _ = fs::remove_file(&app.desktop);
    if let Some(i) = &app.icon {
        let _ = fs::remove_file(i);
    }
    let mut st = State::load();
    st.apps.retain(|a| a.slug != app.slug);
    let _ = st.save();
}
