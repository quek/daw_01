{
  # 開発環境 (NixOS / NixOS-WSL)。`nix develop` で入り、中で `make build` / `make run` 等を打つ。
  description = "daw_01 — VOICEVOX 歌声合成を組み込んだ Rust 製 DAW";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Rust は nixpkgs の rustc ではなく fenix の stable (最新の stable を使う。nixpkgs の rustc は遅れることがある)。
    # 版は flake.lock の fenix の rev で固定され、`nix flake update fenix` で上がる。
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, fenix, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      fx = fenix.packages.${system};
      toolchain = fx.combine [
        fx.stable.cargo
        fx.stable.rustc
        fx.stable.rust-src
        fx.stable.clippy
        fx.stable.rustfmt
      ];
      # 動画 (rsmpeg = FFmpeg 7.1 の ABI)。nixpkgs の 7.1 系 (flake.lock で版が固定される)。
      # --enable-gpl の build だが daw_01 自体が GPL-3.0-or-later (NOTICE)。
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
      # プラグインが探すライブラリの一式。NixOS には /usr/lib が無いので、普通の Linux のデスクトップなら見つかるものを 1 つの
      # 置き場にまとめ、audit.so が「どこにも無かったときに最後に見る場所」として足す (理由は daw_plugin_host/src/plugin_env.rs、
      # 仕組みは daw_plugin_host/plugin_libs_audit.c)。同じ名前は先に書いた方を使う。
      # 選び方: 普通のデスクトップにあるもの + プラグインの土台 (JUCE / VSTGUI) が名前で探すもの + DAW が扱う音声の形式。
      pluginLibs = pkgs.runCommandCC "daw01-plugin-libs"
        {
          libs = map (p: "${pkgs.lib.getLib p}/lib") (
            (with pkgs; [
              pipewire.jack # libjack は PipeWire の互換版 (下の一覧の libjack2 より先に)
              stdenv.cc.cc # libgomp / libatomic など
              # 音声の形式と、その変換
              ffmpeg
              lame
              libmpg123
              libsndfile
              flac
              libogg
              libvorbis
              libopus
              opusfile
              wavpack
              twolame
              libmad
              faad2
              libsamplerate
              soxr
              fftw
              fftwFloat
              # VSTGUI (libxkbcommon の X11 側は libxkbcommon に入っている)
              libxcb-cursor
              gtkmm3
              curl # 普通の Linux と同じ OpenSSL 版 (symbol の版が CURL_OPENSSL_4)。下の一覧の GnuTLS 版より先に
              gtk3
              sqlite
              libpng
              libuuid
            ])
            # 普通のデスクトップにあるはずのもの (AppImage の excludelist が元。nixpkgs が保守している)。
            ++ pkgs.appimageTools.defaultFhsEnvArgs.multiPkgs pkgs
          );
        } ''
        mkdir -p $out/lib
        for dir in $libs; do
          for file in "$dir"/lib*.so*; do
            # sanitizer (gcc に付いてくる) は、後から読むとプロセスごと終わらせる。GnuTLS 版の curl は soname が OpenSSL 版と同じで、
            # 先に載ると OpenSSL 版を求めるプラグインが開けなくなる。
            [[ -f "$file" && "$file" != *.py && "$file" != *san.so* && "$file" != */libcurl-gnutls.so* ]] && [ ! -e "$out/lib/''${file##*/}" ] && ln -s "$file" "$out/lib/"
          done
        done
        $CC -O2 -Wall -Werror -shared -fPIC -nostdlib -ffreestanding -fno-stack-protector -DLIBS_DIR="\"$out/lib\"" \
          ${./daw_plugin_host/plugin_libs_audit.c} -o $out/audit.so
      '';
    in
    {
      packages.${system}.pluginLibs = pluginLibs;
      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = with pkgs; [
          toolchain
          pkg-config
          gnumake
          git
          python3
          cargo-deny # make audit / license-check
          # rfd (既定の xdg-portal backend) のダイアログ: 確認・通知のダイアログは常に zenity を起こし、ファイルの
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
        ];
        buildInputs = with pkgs; [
          alsa-lib # cpal / midir (ALSA)
          pipewire # cpal の PipeWire host (libpipewire-0.3 / libspa-0.2 を pkg-config で引く)
          alsa-plugins # ALSA → PulseAudio (WSLg) の中継 (pcm "pulse")
          dbus # audio_thread_priority (rtkit 経由の RT 昇格)、rfd (portal。dlopen なので下の LD_LIBRARY_PATH にも載せる)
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
          export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (runtimeLibs ++ [ pkgs.alsa-lib pkgs.dbus ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
          # rsmpeg (rusty_ffmpeg) が引く FFmpeg と binding (揃っているかは `make ffmpeg-env` が見る)。
          # FFmpeg の ffmpeg / ffprobe コマンドはテストの fixture 作り (daw_gui::test_ffmpeg) が使う。
          export FFMPEG_LIBS_DIR="${ffmpeg.lib}/lib"
          # rusty_ffmpeg は `FFMPEG_LIBS_DIR` を既定で static link する (nixpkgs は共有ライブラリだけ)。
          export FFMPEG_LINK_MODE=dynamic
          export FFMPEG_INCLUDE_DIR="${ffmpeg.dev}/include"
          export FFMPEG_BINDING_PATH="$(git rev-parse --show-toplevel 2>/dev/null || pwd)/daw_gui/ffmpeg/binding_ffmpeg_7.1_linux.rs"
          export FFMPEG_BIN_DIR="${ffmpeg.bin}/bin"
          export PATH="$FFMPEG_BIN_DIR:$PATH"
          # プラグインが探すライブラリの置き場 (daw_plugin_host の exe に場所を焼く。daw_plugin_host/src/plugin_env.rs)。
          export DAW01_PLUGIN_LIBS="${pluginLibs}"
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
