{
  # Linux (NixOS / NixOS-WSL) の開発環境。`nix develop` で入り、中で `make build` / `make run` 等を打つ。
  # Windows の開発環境は rustup + MSVC で、このファイルは使わない。
  description = "daw_01 — VOICEVOX 歌声合成を組み込んだ Rust 製 DAW";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Rust は nixpkgs の rustc ではなく fenix の stable (Windows の rustup stable と同じ版に追従させる)。
    # x86_64-pc-windows-msvc の std を足すのは、Linux から Windows 向けの型検査
    # (`cargo check --target x86_64-pc-windows-msvc`) を回して Windows 側を壊していないか確かめるため。
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, fenix, ... }:
    let
      system = "x86_64-linux";
      # unfree は VOICEVOX のエンジン (voicevox-engine) が引く core / onnxruntime / 音声ライブラリだけ許す。
      pkgs = import nixpkgs {
        inherit system;
        config.allowUnfreePredicate = pkg: builtins.elem (nixpkgs.lib.getName pkg) [
          "voicevox-core"
          "voicevox-onnxruntime"
        ];
      };
      fx = fenix.packages.${system};
      toolchain = fx.combine [
        fx.stable.cargo
        fx.stable.rustc
        fx.stable.rust-src
        fx.stable.clippy
        fx.stable.rustfmt
        fx.targets.x86_64-pc-windows-msvc.stable.rust-std
      ];
      # 動画 (rsmpeg = FFmpeg 7.1 の ABI)。Windows は BtbN の LGPL 版を third_party に置くが、Linux は nixpkgs の
      # 7.1 系 (flake.lock で版が固定される)。--enable-gpl の build だが daw_01 自体が GPL-3.0-or-later (NOTICE)。
      ffmpeg = pkgs.ffmpeg_7-headless;
      # WSLg: ALSA の既定 (cpal の出入り口) を WSLg の PulseAudio ($PULSE_SERVER) へ向けた alsa.conf。NixOS-WSL の
      # /etc/alsa/conf.d は既定を PipeWire にするが、PipeWire には WSLg への sink が無いので鳴らない。後ろに上書きを
      # 重ねるだけでは効かない (/etc/alsa/conf.d は alsa.conf の @hooks で最後に読まれ、そちらが勝つ) ので、標準の
      # alsa.conf から /etc/alsa/conf.d の読み込みを外し、既定を pulse にする。外し損ねたら build で落とす。
      alsaWslg = pkgs.runCommand "alsa-wslg.conf" { } ''
        sed '\|"/etc/alsa/conf.d"|d' ${pkgs.alsa-lib}/share/alsa/alsa.conf > $out
        if grep -q '"/etc/alsa/conf.d"' $out; then
          echo "alsa-wslg.conf: could not drop /etc/alsa/conf.d from alsa.conf" >&2
          exit 1
        fi
        printf '%s\n' 'pcm.!default { type pulse }' 'ctl.!default { type pulse }' >> $out
      '';
      # 実行時に dlopen されるもの (winit の X11 / Wayland、wgpu の Vulkan / GL)。
      # NixOS には /usr/lib が無いので LD_LIBRARY_PATH で渡す。
      runtimeLibs = with pkgs; [
        libxkbcommon
        wayland
        vulkan-loader
        libGL
        libx11
        libxcursor
        libxi
        libxrandr
        libxfixes # winit-x11 0.31 が dlopen する (0.30 は不要だった)
        libxext
        libxcb
      ];
    in
    {
      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = with pkgs; [
          toolchain
          pkg-config
          gnumake
          git
          python3
          cargo-deny # make audit / license-check
          # rfd (0.15、既定の xdg-portal backend) のダイアログ: 確認・通知のダイアログは常に zenity を起こし、ファイルの
          # ダイアログも xdg-desktop-portal が居なければ zenity に落ちる (どちらも無いと黙って Cancel 扱い)。
          zenity
          # pipewire-sys / libspa-sys (cpal の PipeWire host) が build 時に bindgen で binding を作る。libclang の場所と
          # C の include path を渡す hook。
          rustPlatform.bindgenHook
          # プラグインエディタの入れ子 compositor (editor_shell) が起こす私設の Xwayland (docs/plan_wayland_native.md §13.3)。
          xwayland
          # `make test-wayland` (scripts/wl_headless.sh): 私設の sway headless、toplevel の撮影、仮想の入力。
          sway
          grim
          wlrctl
          wtype
          # make test-wayland の D&D の検査: Wayland 側のドラッグ元 / 落とし先 (GTK3)。
          dragon-drop
          # make test-wayland の clipboard の検査: 外のアプリ役 (wl-copy / wl-paste)。
          wl-clipboard
          # 入れ子の X の clipboard の検査: X 側の copy / paste 役。
          xclip
          # 歌声合成のエンジン。daw_gui は localhost:50021 が空いていれば PATH の `voicevox-engine` を起こす
          # (daw_gui/src/voicevox_engine.rs の engine_on_path)。
          voicevox-engine
        ];
        buildInputs = with pkgs; [
          alsa-lib # cpal / midir (ALSA)
          pipewire # cpal の PipeWire host (libpipewire-0.3 / libspa-0.2 を pkg-config で引く)
          alsa-plugins # ALSA → PulseAudio (WSLg) の中継 (pcm "pulse")
          dbus # audio_thread_priority (rtkit 経由の RT 昇格)
          openssl # reqwest (native-tls)
          ffmpeg.lib
          ffmpeg.dev
          # LV2 のホスト (daw_plugin_host の `lv2`。build.rs が pkg-config で lilv-0 を引く)。
          lilv
        ] ++ runtimeLibs;
        # ALSA の plugin (libasound_module_pcm_pulse.so) の置き場。NixOS は既定の検索先に無い。
        ALSA_PLUGIN_DIR = "${pkgs.alsa-plugins}/lib/alsa-lib";
        # 上書きせず前に足す (NixOS-WSL は /usr/lib/wsl/lib = GPU ドライバをここで渡している)。
        shellHook = ''
          export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (runtimeLibs ++ [ pkgs.alsa-lib ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
          # rsmpeg (rusty_ffmpeg) が引く FFmpeg と binding。.cargo/config.toml の [env] は Windows 用の既定で、
          # 既にある環境変数は上書きしない (cargo の [env] の規定) ので、ここで Linux 用に差し替える。
          # FFmpeg の ffmpeg / ffprobe コマンドはテストの fixture 作り (daw_gui::test_ffmpeg) が使う。
          export FFMPEG_LIBS_DIR="${ffmpeg.lib}/lib"
          # rusty_ffmpeg は Windows 以外で `FFMPEG_LIBS_DIR` を既定で static link する (nixpkgs は共有ライブラリだけ)。
          export FFMPEG_LINK_MODE=dynamic
          export FFMPEG_INCLUDE_DIR="${ffmpeg.dev}/include"
          export FFMPEG_BINDING_PATH="$(git rev-parse --show-toplevel 2>/dev/null || pwd)/daw_gui/ffmpeg/binding_ffmpeg_7.1_linux.rs"
          export FFMPEG_BIN_DIR="${ffmpeg.bin}/bin"
          export PATH="$FFMPEG_BIN_DIR:$PATH"
          # LV2 のホストのテスト (daw_plugin_host `lv2::tests`) が読む実物の LV2 bundle (MDA: 音源 + エフェクト、UI 無し)。
          export DAW01_TEST_LV2_MDA="${pkgs.mda_lv2}/lib/lv2/mda.lv2"
          # x42 (transport を読むステップシーケンサ / worker を使う畳み込み / X11 の UI)。bundle の親ディレクトリ。
          export DAW01_TEST_LV2_X42="${pkgs.x42-plugins}/lib/lv2"
          # `make test-wayland` の wgpu を lavapipe に固定する (NVIDIA と lavapipe の両方がある機械で adapter が揺れないように)。
          export DAW01_TEST_LAVAPIPE_ICD="${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json"
          # `make test-wayland` の JUCE の 2 段メニューの検査 (daw_plugin_host/tests/editor_shell_surge.rs)。
          export DAW01_TEST_CLAP_SURGE="${pkgs.surge-xt}/lib/clap/Surge XT.clap"
          # WSLg のときだけ (他の Linux の ALSA の設定は触らない)。
          if [ -S /mnt/wslg/PulseServer ]; then
            export ALSA_CONFIG_PATH="${alsaWslg}"
          fi
        '';
      };
    };
}
