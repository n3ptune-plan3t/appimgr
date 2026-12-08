mod appimage;
mod state;
mod ui;
mod update;

use std::{env, fs, os::unix::process::CommandExt, path::PathBuf, process::Command, time::Duration};

const MIME_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/vnd.appimage">
    <comment>AppImage</comment>
    <glob pattern="*.AppImage" weight="80"/>
    <glob pattern="*.appimage" weight="80"/>
  </mime-type>
</mime-info>
"#;

fn usage() {
    println!(
        "appimgr            open the manager\n\
         appimgr FILE       install FILE (or launch it if it's already in ~/Applications)\n\
         appimgr setup      register as the AppImage handler (double-click support)\n\
         appimgr install FILE   install without the GUI\n\
         appimgr update [--all|SLUG]   update headlessly (for timers/cron)\n\
         appimgr daemon [HOURS]        update in a loop (default 6h)"
    );
}

fn setup() {
    let exe = env::current_exe().expect("current_exe");
    let data = state::xdg_data();
    let apps = data.join("applications");
    let mime = data.join("mime/packages");
    fs::create_dir_all(&apps).unwrap();
    fs::create_dir_all(&mime).unwrap();
    fs::write(mime.join("appimage.xml"), MIME_XML).unwrap();
    let _ = Command::new("update-mime-database").arg(data.join("mime")).status();
    let desk = format!(
        "[Desktop Entry]\nType=Application\nName=AppImage Manager\nComment=Install and update AppImages\n\
         Exec=\"{}\" %f\nIcon=application-x-executable\nTerminal=false\nCategories=System;Settings;\n\
         MimeType=application/vnd.appimage;application/x-iso9660-appimage;\nStartupWMClass=appimgr\n",
        exe.display()
    );
    fs::write(apps.join("appimgr.desktop"), desk).unwrap();
    let _ = Command::new("update-desktop-database").arg(&apps).status();
    let ok = Command::new("xdg-mime")
        .args(["default", "appimgr.desktop", "application/vnd.appimage", "application/x-iso9660-appimage"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    println!("{}", if ok { "registered as AppImage handler" } else { "wrote desktop entry, but xdg-mime failed: set the default app manually" });
}

fn cli_update(args: &[String]) {
    let only = args.iter().find(|a| !a.starts_with("--")).map(String::as_str);
    let mut updated = vec![];
    for (n, r) in update::update_all(only) {
        match r {
            Ok(true) => {
                println!("updated {n}");
                updated.push(n);
            }
            Ok(false) => println!("{n}: up to date"),
            Err(er) => eprintln!("{n}: {er}"),
        }
    }
    if !updated.is_empty() {
        let _ = Command::new("notify-send")
            .arg("AppImage Manager")
            .arg(format!("Updated: {}", updated.join(", ")))
            .status();
    }
}

fn open_file(p: PathBuf) {
    let p = fs::canonicalize(&p).unwrap_or(p);
    let apps = fs::canonicalize(state::apps_dir()).unwrap_or_else(|_| state::apps_dir());
    if p.starts_with(&apps) {
        // already installed: behave like a normal executable
        let _ = appimage::make_exec(&p);
        let err = Command::new(&p).exec();
        eprintln!("appimgr: exec failed: {err}");
        return;
    }
    ui::run(ui::Mode::Install(p));
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => ui::run(ui::Mode::Manage),
        Some("setup") => setup(),
        Some("install") => match args.get(1) {
            Some(f) => match appimage::inspect(std::path::Path::new(f))
                .and_then(|m| appimage::install(std::path::Path::new(f), &m))
            {
                Ok(a) => println!("installed {} -> {}", a.name, a.path.display()),
                Err(e) => {
                    eprintln!("appimgr: {e}");
                    std::process::exit(1);
                }
            },
            None => usage(),
        },
        Some("update") => cli_update(&args[1..]),
        Some("daemon") => {
            let h: u64 = args.get(1).and_then(|x| x.parse().ok()).unwrap_or(6);
            loop {
                cli_update(&[]);
                std::thread::sleep(Duration::from_secs(h * 3600));
            }
        }
        Some("-h") | Some("--help") => usage(),
        Some(p) => open_file(PathBuf::from(p)),
    }
}
