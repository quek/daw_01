#!/usr/bin/env python3
"""daw_gui/tests のテストのプログラムが増えていないか、回らないテストが無いかを見る (`make arch-lint` の check 16)。

`daw_gui/tests` 直下の `.rs` と、`main.rs` を持つディレクトリは、1 つごとに別のプログラムになり、daw_gui の依存
(wgpu / tokio / FFmpeg 等) を丸ごとリンクする。91 本まで増えた 2026-12 には、全件のビルド 1 回で 60 GB 書いていた。
新しい検査は、TARGETS のどれかのモジュールとして足す。

まとめると別の穴が開く: `main.rs` に `mod` を書き忘れたファイルは、コンパイルもされずに黙って回らない。それも見る。

出力は `path 理由` (1 行 1 件)。最後に必ず `TEST-TARGETS-OK <モジュール数>` を出す (途中で落ちたのを「違反なし」と
読ませない)。

使い方: python3 scripts/test_targets.py [--self-test]
"""

import os
import re
import sys
import tempfile
import tomllib

TESTS = "daw_gui/tests"
MANIFEST = "daw_gui/Cargo.toml"

# テストのプログラムの全部。値 = daw_gui を起動してよいか (`make test-nolaunch` は False のものだけを回す)。
TARGETS = {"app_state": False, "ui": False, "launch": True, "real": True, "wayland": True}

# これを含むモジュールは daw_gui を起動する。
LAUNCHES = re.compile(r"CARGO_BIN_EXE_daw_gui|support/script\.rs")
MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", re.M)
PATH_MOD = re.compile(r'^\s*#\[path\s*=\s*"([^"]+)"\]', re.M)


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def rust_files(top):
    for base, _, names in os.walk(top):
        for name in sorted(names):
            if name.endswith(".rs"):
                yield os.path.join(base, name).replace(os.sep, "/")


def parent_module(path, target_root):
    """`path` のモジュールを `mod` で宣言しているはずのファイル (候補) と、その名前。"""
    base, name = os.path.split(path)
    stem = name[:-3]
    if stem == "mod":
        base, stem = os.path.split(base)
    if base == target_root:
        return [f"{base}/main.rs"], stem
    return [f"{base}.rs", f"{base}/mod.rs"], stem


def check(root):
    tests = f"{root}/{TESTS}"
    hits = []
    manifest = tomllib.loads(read(f"{root}/{MANIFEST}"))
    for t in manifest.get("test", []):
        if t.get("name") not in TARGETS or "path" in t:
            hits.append((MANIFEST, f"[[test]] {t.get('name')}: 別のプログラムを足さず、{'/'.join(TARGETS)} のモジュールにする"))

    included = set()
    modules = 0
    for entry in sorted(os.listdir(tests)):
        path = f"{tests}/{entry}"
        if entry.endswith(".rs"):
            hits.append((f"{TESTS}/{entry}", f"別のプログラムになる。{'/'.join(TARGETS)} のモジュールにする"))
        elif os.path.isfile(f"{path}/main.rs") and entry not in TARGETS:
            hits.append((f"{TESTS}/{entry}/main.rs", f"別のプログラムになる。{'/'.join(TARGETS)} のモジュールにする"))

    for target, launches in TARGETS.items():
        top = f"{tests}/{target}"
        if not os.path.isfile(f"{top}/main.rs"):
            raise SystemExit(f"test_targets: {TESTS}/{target}/main.rs が無い (TARGETS が古い)")
        for path in rust_files(top):
            shown = path[len(root) + 1 :]
            text = read(path)
            for rel in PATH_MOD.findall(text):
                included.add(os.path.normpath(os.path.join(os.path.dirname(path), rel)))
            if not launches and LAUNCHES.search(text):
                hits.append((shown, "daw_gui を起動する。起動する検査は launch / real / wayland に置く"))
            if path == f"{top}/main.rs":
                continue
            modules += 1
            parents, stem = parent_module(path, top)
            declared = any(os.path.isfile(p) and stem in MOD.findall(read(p)) for p in parents)
            if not declared:
                hits.append((shown, f"どこからも `mod {stem};` されていないので、コンパイルもされず回らない"))

    # 共有のファイル (main.rs の無いディレクトリ) は、どれかの target が `#[path]` で取り込んでいること。
    for entry in sorted(os.listdir(tests)):
        if entry in TARGETS or not os.path.isdir(f"{tests}/{entry}") or os.path.isfile(f"{tests}/{entry}/main.rs"):
            continue
        for path in rust_files(f"{tests}/{entry}"):
            if os.path.normpath(path) not in included:
                hits.append((path[len(root) + 1 :], "どの target からも取り込まれていない"))
    return hits, modules


def self_test():
    def tree(files):
        root = tempfile.mkdtemp(dir=tmp)
        base = {MANIFEST: '[[test]]\nname = "launch"\n'}
        base |= {f"{TESTS}/{t}/main.rs": "" for t in TARGETS}
        for path, text in (base | files).items():
            os.makedirs(os.path.dirname(f"{root}/{path}"), exist_ok=True)
            with open(f"{root}/{path}", "w", encoding="utf-8") as f:
                f.write(text)
        return [path for path, _ in check(root)[0]]

    with tempfile.TemporaryDirectory() as tmp:
        ok = {
            f"{TESTS}/ui/main.rs": 'mod a;\n#[path = "../support/x.rs"]\nmod x;\n',
            f"{TESTS}/ui/a.rs": "mod inner;\n",
            f"{TESTS}/ui/a/inner.rs": "",
            f"{TESTS}/support/x.rs": "",
            f"{TESTS}/launch/main.rs": 'env!("CARGO_BIN_EXE_daw_gui")',
            f"{TESTS}/scripts/a.js": "",
        }
        cases = [
            ("正しい形", ok, []),
            ("直下の .rs", {f"{TESTS}/new.rs": ""}, [f"{TESTS}/new.rs"]),
            ("知らない main.rs", {f"{TESTS}/new/main.rs": ""}, [f"{TESTS}/new/main.rs"]),
            ("[[test]] の追加", {MANIFEST: '[[test]]\nname = "new"\n'}, [MANIFEST]),
            ("[[test]] の path", {MANIFEST: '[[test]]\nname = "ui"\npath = "x.rs"\n'}, [MANIFEST]),
            ("mod の書き忘れ", {f"{TESTS}/ui/b.rs": ""}, [f"{TESTS}/ui/b.rs"]),
            ("コメントの mod", {f"{TESTS}/ui/b.rs": "", f"{TESTS}/ui/main.rs": "// mod b;\n"}, [f"{TESTS}/ui/b.rs"]),
            ("起動しない側の起動", {f"{TESTS}/ui/main.rs": 'env!("CARGO_BIN_EXE_daw_gui")'}, [f"{TESTS}/ui/main.rs"]),
            ("取り込まれない共有", {f"{TESTS}/support/y.rs": ""}, [f"{TESTS}/support/y.rs"]),
        ]
        for name, files, want in cases:
            got = tree(files)
            if got != want:
                raise SystemExit(f"test_targets: self-test 失敗 ({name}): {got} != {want}")


def main():
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return
    hits, modules = check(os.getcwd())
    for path, why in hits:
        print(path, why)
    print(f"TEST-TARGETS-OK {modules}")


if __name__ == "__main__":
    main()
