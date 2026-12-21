//! デモ撮影用の仮想入力 (キーボード + ポインタ)。1 本の seat デバイスを保ったまま stdin の行を順に流す。
//! キーマップは標準 (us) で、本物の evdev キーコードを送る (物理キーで照合するアプリに届く)。
//! `text` は I240.. を一時的にその文字の keysym へ差し替えて打つ (かなの歌詞用)。
//!
//! 行: abs X Y | down B | up B | click B | wheel DY | key NAME [shift|ctrl|alt]... | hold MODS | release | text STR | sleep MS
//!
//! Wayland (wlr virtual pointer / virtual keyboard) 専用なので、中身は Linux でだけ持つ。

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("vinput: Wayland 専用 (Linux でだけ動く)");
    std::process::exit(1);
}
