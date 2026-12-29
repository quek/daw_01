//! 検証用の起動が読み込むプラグインは、ユーザーの画面と session bus に届かない (`daw_gui::background_run`)。
//!
//! 「ユーザーの session」はこのテストが待ち受ける偽の socket。その場でコンパイルした CLAP が、読み込まれた瞬間に libwayland /
//! libxcb / libdbus の既定の決め方でつなごうとする (エラーのダイアログを出す zenity と同じ)。

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::script;

const PLUGIN: &str = r#"
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CALL(lib, name, type, ...) do { void *l = dlopen(lib, RTLD_NOW); void *f = l ? dlsym(l, name) : 0; \
    if (f) ((type)f)(__VA_ARGS__); else fprintf(out, "missing %s\n", lib); } while (0)
__attribute__((constructor)) static void reach(void) {
    char cmdline[4096] = {0};
    FILE *self = fopen("/proc/self/cmdline", "r");
    fread(cmdline, 1, sizeof cmdline - 1, self);
    fclose(self);
    const char *arg = cmdline + strlen(cmdline) + 1;
    FILE *out = fopen(getenv("REACH_OUT"), "a");
    fprintf(out, "%s\n", strncmp(arg, "--", 2) ? "resident" : arg);
    CALL("libwayland-client.so.0", "wl_display_connect", void *(*)(const char *), 0);
    CALL("libxcb.so.1", "xcb_connect", void *(*)(const char *, int *), 0, 0);
    CALL("libdbus-1.so.3", "dbus_bus_get_private", void *(*)(int, void *), 0, 0);
    if (system("xdg-open http://localhost/")) fprintf(out, "xdg-open failed\n");
    fclose(out);
}
typedef struct { uint32_t v[3]; const char *id, *name, *vendor, *url, *manual, *support, *version, *description; const char *const *features; } desc_t;
static const char *const features[] = {"audio-effect", 0};
static const desc_t desc = {{1, 2, 0}, ID, ID, "", "", "", "", "1", "", features};
static uint32_t count(const void *f) { return 1; }
static const desc_t *get(const void *f, uint32_t i) { return &desc; }
static const void *create(const void *f, const void *host, const char *id) { return 0; }
static const struct { void *count, *get, *create; } factory = {count, get, create};
static _Bool init(const char *path) { return 1; }
static void deinit(void) {}
static const void *get_factory(const char *id) { return strcmp(id, "clap.plugin-factory") ? 0 : &factory; }
__attribute__((visibility("default"))) const struct { uint32_t v[3]; void *init, *deinit, *get_factory; } clap_entry = {{1, 2, 0}, init, deinit, get_factory};
"#;

fn build(path: &Path, id: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let source = path.with_extension("c");
    std::fs::write(&source, PLUGIN).unwrap();
    let status = Command::new("cc").args(["-shared", "-fPIC", "-w", &format!("-DID=\"{id}\""), "-o"]).arg(path).arg(&source).status().expect("cc");
    assert!(status.success());
}

/// `path` で待ち受け、つなぎに来たら `reached` に `name` を残して切る。
fn listen(path: &Path, name: &'static str, reached: &Arc<Mutex<BTreeSet<&'static str>>>) {
    let listener = UnixListener::bind(path).unwrap();
    let reached = Arc::clone(reached);
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            reached.lock().unwrap().insert(name);
        }
    });
}

#[test]
fn plugins_in_a_verification_run_cannot_reach_the_user_session() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (runtime, home, given) = (dir.join("run"), dir.join("home"), dir.join("given"));
    std::fs::create_dir(&runtime).unwrap();
    let (plugin, installed) = (given.join("a.clap"), home.join(".clap/installed.clap"));
    build(&plugin, "test.given");
    build(&installed, "test.installed");
    let reached = Arc::new(Mutex::new(BTreeSet::new()));
    // 変数を消した子が行き着く既定の名前で待つ。
    listen(&runtime.join("wayland-0"), "wayland", &reached);
    listen(&runtime.join("bus"), "bus", &reached);
    listen(&runtime.join("x"), "x", &reached);
    // ユーザーのブラウザの代わり。
    let (bin, opened) = (dir.join("bin"), dir.join("opened"));
    std::fs::create_dir(&bin).unwrap();
    let browser = format!("#!/bin/sh\ntouch '{}'\n", opened.display());
    std::fs::write(bin.join("xdg-open"), browser).unwrap();
    std::fs::set_permissions(bin.join("xdg-open"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let session = |cmd: &mut Command, out: &Path| {
        cmd.env("PATH", &path);
        cmd.env("REACH_OUT", out).env("HOME", &home).env("XDG_DATA_HOME", dir.join("data")).env("CLAP_PATH", &given);
        cmd.env("XDG_RUNTIME_DIR", &runtime).env("WAYLAND_DISPLAY", "wayland-0").env("DISPLAY", runtime.join("x"));
        cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", runtime.join("bus").display()));
        cmd.env_remove("VST3_PATH").env_remove("LV2_PATH");
    };

    // 対照: 切り離さなければ全部に届く (見本が本当につなぎに行く)。
    let control = dir.join("control");
    let host = Path::new(env!("CARGO_BIN_EXE_daw_gui")).with_file_name("daw_plugin_host");
    let mut cmd = Command::new(host);
    session(&mut cmd, &control);
    cmd.arg("--probe-clap").arg(&plugin).output().unwrap();
    assert_eq!(std::fs::read_to_string(&control).unwrap(), "--probe-clap\n");
    assert_eq!(std::mem::take(&mut *reached.lock().unwrap()), BTreeSet::from(["bus", "wayland", "x"]));
    std::fs::remove_file(&opened).expect("見本が URL を開いている");

    let out = dir.join("out");
    script::run_with("plugin_isolation.js", |cmd| {
        session(cmd, &out);
        cmd.arg("--arg").arg(format!("plugin={}", plugin.display())).args(["--arg", "id=test.given"]);
    });
    // 一覧の控えは無いが、走査は頼んだ 1 度だけ。入れてあるプラグイン (`~/.clap`) は読まない。
    let mut loaded: Vec<_> = std::fs::read_to_string(&out).unwrap().lines().map(str::to_owned).collect();
    loaded.sort();
    assert_eq!(loaded, ["--probe-clap", "--scan-plugins", "resident"]);
    assert_eq!(*reached.lock().unwrap(), BTreeSet::new());
    assert!(!opened.exists(), "ブラウザを開かない");
    assert!(!dir.join("data/daw_01/plugin_database.json").exists(), "ユーザーの控えを書き換えない");
}
