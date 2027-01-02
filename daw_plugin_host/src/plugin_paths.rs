//! プラグインの標準検索パスの **Single Source of Truth** (r.md #81)。
//!
//! home とユーザー名は環境変数を直読みせず `dirs` crate / `getpwuid_r` で引く (環境変数は起動経路によって
//! 欠けることがあり、欠けると「見つからなければ静かに 0 件」になる)。
//!
//! ## 一次情報
//!
//! - CLAP: `include/clap/entry.h`
//!   (<https://github.com/free-audio/clap/blob/005fc61583486d7721d8352572879f5f3d7f390f/include/clap/entry.h>)。
//!   標準の位置は `~/.clap` と `/usr/lib/clap`。加えて
//!   ```text
//!   // In addition to the OS-specific default locations above, a CLAP host must query the environment
//!   // for a CLAP_PATH variable, which is a list of directories formatted in the same manner as the host
//!   // OS binary search path (PATH on Unix, separated by `:` ...).
//!   ```
//!   `CLAP_PATH` は **must** (直後の再帰探索は should と書き分けられている)。
//!
//! - VST3: SDK `hosting/module_linux.cpp` の `getModulePaths` ([`vst3_search_roots`])。
//!
//! - nix の profile: `/usr/lib` を持たない NixOS では、パッケージのプラグインは profile の `lib` の下に並ぶ
//!   (NixOS の `environment.pathsToLink` に `/lib`)。nixpkgs の lilv が既定の LV2 の探索パスに
//!   `~/.nix-profile/lib/lv2` と `/run/current-system/sw/lib/lv2` を足しているのと同じ考え方で、CLAP / VST3 / LV2 の
//!   既定に profile を足す ([`nix_profile_lib_dirs`])。nix の無い環境では存在しないので何も足さない。
//!
//! ## 「無い」と「該当しない」を区別する
//!
//! [`clap_search_roots`] / [`vst3_search_roots`] は **存在するディレクトリだけ**を
//! 返す。 存在しないルートを黙って落とすのではなく、 呼び出し側が
//! 「ルートが 1 つも無い」と「ルートはあったが .clap が 0 個」を区別できるよう、
//! 返すのは常に「実在するルートの列」であって Result ではない。

use std::path::{Path, PathBuf};

/// CLAP 仕様が定める検索ルート (実在するものだけ)。
///
/// 順序は entry.h の記載順 → `CLAP_PATH` の順。 `CLAP_PATH` は仕様上ホストの
/// 義務なので、 標準位置が 1 つも無くても必ず見る。
pub fn clap_search_roots() -> Vec<PathBuf> {
    let mut roots = if only_env_paths() { Vec::new() } else { standard_clap_roots() };
    roots.extend(env_path_list("CLAP_PATH"));
    existing_unique(roots)
}

/// VST3 の検索ルート (実在するものだけ)。SDK `hosting/module_linux.cpp` の `getModulePaths`:
///
/// ```text
/// VST3 component locations on linux :
/// User privately installed : $HOME/.vst3/
/// Distribution installed   : /usr/lib64/vst3/, /usr/lib/vst3/
/// Locally installed        : /usr/local/lib64/vst3/, /usr/local/lib/vst3/
/// Application              : /$APPFOLDER/vst3/
/// ```
///
/// 加えて nix の profile の `lib/vst3` ([`nix_profile_lib_dirs`]) と、`VST3_PATH` (`PATH` と同じ `:` 区切り) を見る。
/// `VST3_PATH` は仕様には無いが DAW (Ardour / Carla) が読む慣習 (CLAP の `CLAP_PATH` と同じ役)。
pub fn vst3_search_roots() -> Vec<PathBuf> {
    let mut roots = if only_env_paths() { Vec::new() } else { standard_vst3_roots() };
    roots.extend(env_path_list("VST3_PATH"));
    existing_unique(roots)
}

fn standard_vst3_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".vst3"));
    }
    for dir in ["/usr/lib64/vst3", "/usr/lib/vst3", "/usr/local/lib64/vst3", "/usr/local/lib/vst3"] {
        roots.push(PathBuf::from(dir));
    }
    if let Some(app_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
    {
        roots.push(app_dir.join("vst3"));
    }
    roots.extend(nix_profile_lib_dirs().into_iter().map(|d| d.join("vst3")));
    roots
}

/// VST3 のプリセットの場所 (実在するものだけ。開発者ポータルの `Preset Locations`、この下は `会社/プラグイン/`):
///
/// ```text
/// User            $HOME/.vst3/presets/
/// Shared_Factory  /usr/share/vst3/presets/、/usr/local/share/vst3/presets/
/// App_Factory     [$APPFOLDER]/vst3/presets/
/// ```
///
/// 加えて、nix の profile の `share/vst3/presets` と、`VST3_PATH` の各場所の `presets`。
pub fn vst3_preset_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = env_path_list("VST3_PATH").into_iter().map(|d| d.join("presets")).collect();
    if !only_env_paths() {
        roots.extend(dirs::home_dir().map(|home| home.join(".vst3/presets")));
        roots.extend(["/usr/share/vst3/presets", "/usr/local/share/vst3/presets"].map(PathBuf::from));
        let exe = std::env::current_exe().ok();
        roots.extend(exe.as_deref().and_then(Path::parent).map(|dir| dir.join("vst3/presets")));
        roots.extend(nix_profile_lib_dirs().iter().filter_map(|lib| Some(lib.parent()?.join("share/vst3/presets"))));
    }
    existing_unique(roots)
}

/// 環境変数で挙げた場所だけを見るか ([`common::plugin_db::SCAN_ONLY_ENV_PATHS`])。
fn only_env_paths() -> bool {
    std::env::var_os(common::plugin_db::SCAN_ONLY_ENV_PATHS).is_some()
}

/// nix の profile の `lib` (module doc。存在するかは使う側が見る)。
/// - `~/.nix-profile` — `nix profile install` / standalone の home-manager
/// - `/etc/profiles/per-user/<user>` — `users.users.<user>.packages` / home-manager の `useUserPackages`
/// - `/run/current-system/sw` — NixOS の `environment.systemPackages`
///
/// 並びは、同じ物が 2 か所にあるとき nix が優先する順 (`NIX_PROFILES` は後ろほど優先するので、その逆)。
///
/// ユーザー名は環境変数 (`$USER`) ではなく OS に聞く (module doc)。
pub fn nix_profile_lib_dirs() -> Vec<PathBuf> {
    let own = dirs::home_dir().map(|home| home.join(".nix-profile/lib"));
    let per_user = user_name().map(|user| Path::new("/etc/profiles/per-user").join(user).join("lib"));
    own.into_iter().chain(per_user).chain([PathBuf::from("/run/current-system/sw/lib")]).collect()
}

/// 自分のユーザー名 (`getpwuid_r(getuid())`)。
fn user_name() -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt;
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut result = std::ptr::null_mut();
    // SAFETY: buffer と出力先は呼び出しの間生きている。成功したら `pw_name` は `buf` の中を指す NUL 終端の文字列。
    let rc = unsafe { libc::getpwuid_r(libc::getuid(), &raw mut pwd, buf.as_mut_ptr(), buf.len(), &raw mut result) };
    if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
    Some(std::ffi::OsStr::from_bytes(name.to_bytes()).to_owned())
}

/// LV2 の探索パス (lilv の `LILV_OPTION_LV2_PATH` に渡す、`:` 区切り)。`LV2_PATH` が設定されていれば `None` —
/// lilv がそれを読む (lilv.h: この option は「overrides the LV2_PATH from the environment」なので、ユーザーの指定を
/// 潰さないよう渡さない)。中身は lilv の既定 (`~/.lv2:/usr/local/lib/lv2:/usr/lib/lv2`) に nix の profile
/// ([`nix_profile_lib_dirs`]) を足したもの。
pub fn lv2_search_path() -> Option<std::ffi::OsString> {
    if std::env::var_os("LV2_PATH").is_some() {
        return None;
    }
    if only_env_paths() {
        return Some(std::ffi::OsString::new());
    }
    let mut roots = Vec::new();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".lv2"));
    }
    roots.push(PathBuf::from("/usr/local/lib/lv2"));
    roots.push(PathBuf::from("/usr/lib/lv2"));
    roots.extend(nix_profile_lib_dirs().into_iter().map(|d| d.join("lv2")));
    std::env::join_paths(roots).ok()
}

fn standard_clap_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".clap"));
    }
    roots.push(PathBuf::from("/usr/lib/clap"));
    roots.extend(nix_profile_lib_dirs().into_iter().map(|d| d.join("clap")));
    roots
}

/// `PATH` と同じ形式のディレクトリ列を持つ環境変数を分解する。
/// 区切りは `:`。
fn env_path_list(name: &str) -> Vec<PathBuf> {
    let Some(raw) = std::env::var_os(name) else {
        return Vec::new();
    };
    std::env::split_paths(&raw)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// 実在するディレクトリだけを、 与えられた順序を保って重複なく返す。
///
/// 重複除去は必須。 ルートが複数になったことで、 同じプラグインが 2 つの
/// ルートから見えるとピッカーに二重登録される (ルートが 1 本だった頃は
/// 表面化しなかった)。
///
/// **返すのは与えられた形のパス (絶対パスにするだけ) で、symlink を解いた実体のパスではない。** 実体は同じ
/// ディレクトリかの判定にだけ使う。走査結果のパスは plugin DB の cache に残るので、解いた形を返すと、nix の
/// profile (`/etc/profiles/per-user/<user>` → `/nix/store/<hash>-user-environment`) では世代を切り替えるたびに
/// cache が古い store のパスを指し、その世代が GC されると読み込めなくなる (2026-12-12 に、1 日で 3 つの
/// 違う hash が DB に入ったのを確認)。
fn existing_unique(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    let mut unique = Vec::new();
    for root in roots {
        // canonicalize は存在確認も兼ねる。 失敗 (= 存在しない / 権限が無い)
        // したルートは静かに落とさず、 単に候補から外す。
        let Ok(real) = root.canonicalize() else {
            continue;
        };
        if !real.is_dir() || seen.contains(&real) {
            continue;
        }
        let Ok(absolute) = std::path::absolute(&root) else {
            continue;
        };
        seen.push(real);
        unique.push(absolute);
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_path_list_splits_on_colons() {
        // SAFETY: single-threaded unit test; no other thread reads the env here.
        unsafe { std::env::set_var("DAW01_TEST_PATH_LIST", "/a:/b") };
        let list = env_path_list("DAW01_TEST_PATH_LIST");
        unsafe { std::env::remove_var("DAW01_TEST_PATH_LIST") };
        assert_eq!(list, [PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn env_path_list_is_empty_when_unset() {
        assert!(env_path_list("DAW01_TEST_PATH_LIST_UNSET").is_empty());
    }

    #[test]
    fn existing_unique_drops_missing_and_duplicate_roots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().to_path_buf();
        let missing = real.join("does-not-exist");
        let roots = existing_unique(vec![real.clone(), missing, real]);
        assert_eq!(roots.len(), 1, "got {roots:?}");
    }

    /// nix の profile の形: ルートが symlink でも、返すのは symlink の側のパス (世代が替わっても変わらない)。
    #[test]
    fn existing_unique_keeps_the_given_path_of_a_symlinked_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let generation = dir.path().join("generation-1");
        std::fs::create_dir(&generation).expect("mkdir");
        let profile = dir.path().join("profile");
        std::os::unix::fs::symlink(&generation, &profile).expect("symlink");
        let roots = existing_unique(vec![profile.clone(), generation]);
        assert_eq!(roots, vec![profile]);
    }
}
