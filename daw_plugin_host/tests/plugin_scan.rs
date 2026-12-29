//! `--scan-plugins` を、その場でコンパイルした小さなプラグインで回す。

use std::path::Path;
use std::process::Command;

use common::plugin_db::{PluginDatabase, SCAN_ONLY_ENV_PATHS};
use common::plugin_format::PluginFormat;

fn cc(source: &Path, out: &Path, args: &[&str]) {
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let status = Command::new("cc").args(["-shared", "-fPIC", "-w"]).args(args).arg("-o").arg(out).arg(source).status().expect("cc");
    assert!(status.success());
}

/// `clap` / `vst3` (`:` 区切り) だけを走査する。
fn scan(home: &Path, clap: &str, vst3: &str) -> PluginDatabase {
    let mut host = Command::new(env!("CARGO_BIN_EXE_daw_plugin_host"));
    host.arg("--scan-plugins").env("XDG_DATA_HOME", home).env(SCAN_ONLY_ENV_PATHS, "1");
    host.env("CLAP_PATH", clap).env("VST3_PATH", vst3).env_remove("LV2_PATH");
    let out = host.output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout);
    out.lines().find_map(|line| serde_json::from_str(line).ok()).unwrap_or_else(|| panic!("一覧が出ていない: {out}"))
}

/// class を 1 つだけ持つ VST3。
const VST3: &str = r#"
#include <string.h>
typedef struct { char cid[16]; int cardinality; char category[32], name[64]; } info_t;
static int no() { return 1; }
static int one() { return 1; }
static int info(void *self, int index, info_t *out) {
    memset(out, 0, sizeof *out);
    memset(out->cid, 7, 16);
    strcpy(out->category, "Audio Module Class");
    strcpy(out->name, "Twice");
    return 0;
}
static void *vtbl[] = {no, one, one, no, one, info, no};
static void **factory = vtbl;
void *GetPluginFactory(void) { return &factory; }
char ModuleEntry(void *handle) { return 1; }
char ModuleExit(void) { return 1; }
"#;

/// 同じ class が 2 か所にあれば、探す順で先の方だけを出す。
#[test]
fn a_vst3_class_found_twice_comes_from_the_first_place() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let source = dir.join("vst3.c");
    std::fs::write(&source, VST3).unwrap();
    // パスの順では後になる方を、先に探す。
    let (first, second) = (dir.join("z_user/twice.vst3"), dir.join("a_global/twice.vst3"));
    cc(&source, &first, &[]);
    cc(&source, &second, &[]);
    let db = scan(dir, "", &format!("{}/z_user:{}/a_global", dir.display(), dir.display()));
    let found: Vec<&Path> = db.entries().iter().filter(|e| e.format == PluginFormat::Vst3).map(|e| e.path.as_path()).collect();
    assert_eq!(found, [first.as_path()]);
}
