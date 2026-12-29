//! `--scan-plugins` を、その場でコンパイルした小さなプラグインで回す。

use std::path::Path;
use std::process::Command;

use common::plugin_db::{PluginDatabase, SCAN_ONLY_ENV_PATHS};
use common::plugin_format::PluginFormat;
use common::unreadable_plugin::ScanProblem;

fn cc(source: &Path, out: &Path, args: &[&str]) {
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let status = Command::new("cc").args(["-shared", "-fPIC", "-w"]).args(args).arg("-o").arg(out).arg(source).status().expect("cc");
    assert!(status.success());
}

/// `clap` / `vst3` (`:` 区切り) だけを走査する。
fn scan(home: &Path, clap: &str, vst3: &str) -> PluginDatabase {
    scan_with(home, clap, vst3, &[])
}

fn scan_with(home: &Path, clap: &str, vst3: &str, args: &[&str]) -> PluginDatabase {
    let mut host = Command::new(env!("CARGO_BIN_EXE_daw_plugin_host"));
    host.arg("--scan-plugins").args(args).env("XDG_DATA_HOME", home).env(SCAN_ONLY_ENV_PATHS, "1");
    host.current_dir(home).env("CLAP_PATH", clap).env("VST3_PATH", vst3).env_remove("LV2_PATH");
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

/// 読むと落ちるファイルと、戻ってこないファイルがあっても、残りは全部一覧に出る。読めなかった物は理由と一緒に返る。
#[test]
fn files_that_crash_or_hang_do_not_hide_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../daw_gui/tests/fixtures/odd_clap.c");
    // 読む順 (パスの順) に、正常な物と混ぜる。
    let files = [("a", ""), ("b", "-DABORTS"), ("c", ""), ("d", "-DSLEEPS"), ("e", ""), ("f", "text"), ("g", "-DABORTS")];
    for (name, behaviour) in files {
        let out = dir.join(format!("clap/{name}.clap"));
        match behaviour {
            "text" => std::fs::write(&out, "not a plugin").unwrap(),
            _ => cc(&source, &out, &[&format!("-DID=\"test.{name}\""), if behaviour.is_empty() { "-pthread" } else { behaviour }]),
        }
    }
    let clap = dir.join("clap").display().to_string();
    let read = |db: &PluginDatabase| -> Vec<String> {
        db.entries().iter().filter(|e| e.format == PluginFormat::Clap).map(|e| e.id.clone()).collect()
    };
    let db = scan_with(dir, &clap, "", &["--limit-ms", "1500"]);
    assert_eq!(read(&db), ["test.a", "test.c", "test.e"]);
    let unreadable: Vec<(String, &ScanProblem)> = db.unreadable().iter().map(|u| (u.name(), &u.problem)).collect();
    let [(b, crashed), (d, hung), (f, ScanProblem::Failed(_)), (g, also_crashed)] = &unreadable[..] else { panic!("{unreadable:?}") };
    assert_eq!([b, d, f, g], ["b", "d", "f", "g"]);
    assert_eq!([*crashed, *hung, *also_crashed], [&ScanProblem::Crashed, &ScanProblem::Hung, &ScanProblem::Crashed]);
    assert!(db.unreadable().iter().all(|u| u.is_unchanged()));
    // 固まったプラグインが起こしたプロセスも残らない (作業フォルダで見分ける)。
    let here = std::fs::read_dir("/proc").unwrap().flatten().filter(|p| std::fs::read_link(p.path().join("cwd")).is_ok_and(|cwd| cwd == dir));
    assert_eq!(here.count(), 0);

    // 飛ばすよう頼まれたファイルには触らない。
    let skip: Vec<String> = db.unreadable().iter().flat_map(|u| ["--skip".into(), u.path.display().to_string()]).collect();
    let again = scan_with(dir, &clap, "", &skip.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(read(&again), ["test.a", "test.c", "test.e"]);
    assert!(again.unreadable().is_empty());
}
