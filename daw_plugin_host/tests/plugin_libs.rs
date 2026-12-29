//! プラグインが探すライブラリを、本物の exe の中で見つけられる (`src/plugin_env.rs` / `plugin_libs_audit.c`)。
//!
//! その場でコンパイルした小さな DSO を `--probe-clap` に読ませる。DSO は読み込まれた瞬間に (Renoise Redux が libjack を探すのと
//! 同じ時期) `dlopen` して、どのファイルが来たかを書き残す。

use std::path::Path;
use std::process::Command;

const HOST: &str = env!("CARGO_BIN_EXE_daw_plugin_host");

const PLUGIN: &str = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <link.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
/* 実際に載っているファイル (`l_name` は、audit が読み替える前の探し先のまま)。 */
static const char *mapped_file(const void *address) {
    static char line[4096];
    unsigned long start, end;
    FILE *maps = fopen("/proc/self/maps", "r");
    char *path = NULL;
    while (!path && fgets(line, sizeof line, maps))
        if (sscanf(line, "%lx-%lx", &start, &end) == 2 && start <= (unsigned long)address && (unsigned long)address < end)
            path = strchr(line, '/');
    fclose(maps);
    if (path) path[strcspn(path, "\n")] = 0;
    return path ? path : "?";
}
__attribute__((constructor)) static void probe(void) {
    FILE *out = fopen(getenv("PROBE_OUT"), "w");
    const char *names[] = {"libjack.so.0", "libmpg123.so.0", "libmp3lame.so.0", "libXss.so.1", "libm.so.6", "libno_such.so.1"};
    for (int i = 0; i < 6; i++) {
        struct link_map *map = NULL;
        void *lib = dlopen(names[i], RTLD_NOW);
        if (lib) dlinfo(lib, RTLD_DI_LINKMAP, &map);
        fprintf(out, "%s=%s\n", names[i], map ? mapped_file(map->l_ld) : "");
    }
    /* 普通の Linux でビルドしたプラグインが求める版。 */
    void *curl = dlopen("libcurl.so", RTLD_NOW);
    fprintf(out, "curl=%s\n", curl && dlvsym(curl, "curl_easy_init", "CURL_OPENSSL_4") ? "openssl" : "");
    fflush(out);
    /* プラグインが起こす子プロセスに何が渡るか。 */
    setenv("OUT", getenv("PROBE_OUT"), 1);
    if (system("env | grep -E '^(LD_AUDIT|DAW01_PLUGIN_LIBS_REEXECUTED)=' >> \"$OUT\"")) {}
    fclose(out);
}
"#;

fn cc(dir: &Path, source: &str, args: &[&str]) {
    std::fs::write(dir.join("source.c"), source).unwrap();
    let status = Command::new("cc").current_dir(dir).args(["-shared", "-fPIC", "source.c"]).args(args).status().expect("cc");
    assert!(status.success());
}

/// `plugin` を読ませ、`名前=来たファイル` と子プロセスの環境の行を返す。
fn probe(dir: &Path, plugin: &str, ld_audit: Option<&str>) -> Vec<String> {
    let out = dir.join("out");
    let mut host = Command::new(HOST);
    host.arg("--probe-clap").arg(dir.join(plugin)).env("PROBE_OUT", &out).env("XDG_DATA_HOME", dir).env_remove("LD_AUDIT");
    // dev shell の分は、最後ではなく先に見る場所。
    host.env_remove("LD_LIBRARY_PATH");
    if let Some(value) = ld_audit {
        host.env("LD_AUDIT", value);
    }
    host.output().unwrap();
    std::fs::read_to_string(&out).unwrap().lines().map(str::to_owned).collect()
}

#[test]
fn plugins_find_desktop_libraries_and_keep_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let libs = std::env::var("DAW01_PLUGIN_LIBS").expect("flake.nix が渡す");
    cc(dir, PLUGIN, &["-o", "plain.clap"]);
    let found = probe(dir, "plain.clap", None);
    for name in ["libjack.so.0", "libmpg123.so.0", "libmp3lame.so.0", "libXss.so.1"] {
        let file = std::fs::canonicalize(format!("{libs}/lib/{name}")).unwrap();
        assert!(found.contains(&format!("{name}={}", file.display())), "{found:?}");
    }
    assert!(found.contains(&"libno_such.so.1=".to_owned()), "{found:?}");
    // 置き場に無い glibc のものは、今までどおり glibc から来る。
    assert!(found.iter().any(|line| line.starts_with("libm.so.6=/")), "{found:?}");
    assert!(found.contains(&"curl=openssl".to_owned()), "{found:?}");
    assert_eq!(found.len(), 7, "子プロセスに audit が渡っている: {found:?}");

    // 同梱のものは、RUNPATH でも RPATH でもプラグイン自身のものが来る。
    cc(dir, "int bundled;", &["-Wl,-soname,libjack.so.0", "-o", "libjack.so.0"]);
    for (plugin, tags) in [("runpath.clap", "-Wl,--enable-new-dtags"), ("rpath.clap", "-Wl,--disable-new-dtags")] {
        cc(dir, PLUGIN, &[tags, "-Wl,-rpath,$ORIGIN", "-o", plugin]);
        let found = probe(dir, plugin, None);
        assert!(found.contains(&format!("libjack.so.0={}/libjack.so.0", dir.display())), "{plugin}: {found:?}");
    }

    // 元からあった LD_AUDIT は、子プロセスにそのまま渡る。
    let audit = format!("{libs}/audit.so");
    assert_eq!(probe(dir, "plain.clap", Some(&audit)).last(), Some(&format!("LD_AUDIT={audit}")));
}
