//! 親 (daw_gui) ↔ 子 (daw_audio / daw_plugin_host) の 1 本の双方向 byte stream の口。
//! 中を流れる message は [`crate::wire`] の framing、handshake は [`crate::client`] と daw_gui の bootstrap。
//!
//! - Windows: named pipe `\\.\pipe\daw_01_<親 pid>_<kind>`。
//! - Linux: Unix domain socket `<runtime dir>/daw_01_<親 pid>_<kind>.sock`。置き場は本人だけが入れる (0700)
//!   ディレクトリ ([`runtime_dir`]) なので、他のユーザーのプロセスが繋ぎに来られない。
//!
//! 親は子を spawn する **前に** [`Server::bind`] し (子が先に繋ぎに来ても待たせる)、子は [`connect`] する。
//! 1 本の endpoint に繋ぐ子は 1 つ: [`Server::accept`] は最初の 1 本を返して受け口を閉じる。

use anyhow::{Context, Result};

use crate::protocol::ChildKind;

/// 親 `parent_pid` が `kind` の子と話す endpoint (Windows は pipe 名、Linux は socket のパス)。
///
/// # Errors
/// Linux で本人だけの置き場を用意できない ([`runtime_dir`])。
pub fn endpoint(parent_pid: u32, kind: ChildKind) -> Result<String> {
    #[cfg(windows)]
    {
        Ok(format!(r"\\.\pipe\daw_01_{}_{}", parent_pid, kind.as_str()))
    }
    #[cfg(unix)]
    {
        let path = runtime_dir()?.join(format!("daw_01_{}_{}.sock", parent_pid, kind.as_str()));
        // 子へは argv で渡すので UTF-8 の文字列にする (化けたパスで繋ぎに行かせない)。
        path.into_os_string()
            .into_string()
            .map_err(|p| anyhow::anyhow!("socket path is not UTF-8: {}", std::path::Path::new(&p).display()))
    }
}

/// 本人だけが入れる (0700) 実行時の置き場 (IPC の socket・single-instance の lock)。`$XDG_RUNTIME_DIR` (logind が
/// ユーザーごとに 0700 で用意する。XDG Base Directory) が無ければ `<temp>/daw_01-<uid>` を 0700 で作る — 共有の
/// `/tmp` に直接置くと、他のユーザーが先に同じ名前を作って居座れる。既にあるものは「自分の持ち物の、他人が
/// 入れないディレクトリ」であることを確かめてから使う。
///
/// # Errors
/// 作れない、または既にあるものが上の条件を満たさない。
#[cfg(unix)]
pub fn runtime_dir() -> Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).filter(|d| d.is_dir()) {
        return Ok(dir);
    }
    // SAFETY: 引数なしの system call。
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir().join(format!("daw_01-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("failed to create {}", dir.display())),
    }
    let meta = std::fs::symlink_metadata(&dir).with_context(|| format!("failed to stat {}", dir.display()))?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "{} is not a private directory of this user (uid {uid}, mode 0700)",
        dir.display()
    );
    Ok(dir)
}

/// 親側の stream。
#[cfg(windows)]
pub type ParentStream = tokio::net::windows::named_pipe::NamedPipeServer;
#[cfg(unix)]
pub type ParentStream = tokio::net::UnixStream;

/// 子側の stream。
#[cfg(windows)]
pub type ChildStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
pub type ChildStream = tokio::net::UnixStream;

/// 親側の受け口 (子 1 つぶん)。tokio runtime の中で作ること。
pub struct Server {
    #[cfg(windows)]
    pipe: ParentStream,
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(unix)]
    path: std::path::PathBuf,
}

impl Server {
    /// `endpoint` で受け始める。同じ endpoint を作り直す (子の respawn) とき、Linux は前の受け口の socket ファイルが
    /// 残っていても消して作り直す (Windows は `first_pipe_instance` で、前の pipe が開いたままなら失敗する)。
    pub fn bind(endpoint: &str) -> Result<Self> {
        #[cfg(windows)]
        {
            let pipe = tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(endpoint)
                .with_context(|| format!("failed to create pipe {endpoint}"))?;
            Ok(Self { pipe })
        }
        #[cfg(unix)]
        {
            let path = std::path::PathBuf::from(endpoint);
            // 前の子の受け口 (accept 前に諦めた / 落ちたプロセスの残り) が残っていると bind が EADDRINUSE で失敗する。
            // 名前に自分の pid が入るので、残っているのは自分の物か、同じ pid だった過去のプロセスの物だけ。
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("failed to remove stale socket {endpoint}")),
            }
            let listener = tokio::net::UnixListener::bind(&path)
                .with_context(|| format!("failed to bind socket {endpoint}"))?;
            Ok(Self { listener, path })
        }
    }

    /// 子が繋いでくるのを待ち、その stream を返す (受け口は閉じる)。
    pub async fn accept(self) -> Result<ParentStream> {
        #[cfg(windows)]
        {
            self.pipe.connect().await.context("failed to accept client")?;
            Ok(self.pipe)
        }
        #[cfg(unix)]
        {
            let (stream, _) = self.listener.accept().await.context("failed to accept client")?;
            Ok(stream)
            // `self` の drop で socket のファイルを消す (繋がった stream は生き続ける)。
        }
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 子側: 親の受け口へ繋ぐ。
pub async fn connect(endpoint: &str) -> Result<ChildStream> {
    #[cfg(windows)]
    {
        tokio::net::windows::named_pipe::ClientOptions::new()
            .open(endpoint)
            .with_context(|| format!("failed to open pipe {endpoint}"))
    }
    #[cfg(unix)]
    {
        tokio::net::UnixStream::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect socket {endpoint}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn endpoint_は親の_pid_と子の種類を名前に持つ() {
        assert_eq!(endpoint(1234, ChildKind::Audio).unwrap(), r"\\.\pipe\daw_01_1234_audio");
        assert_eq!(endpoint(5678, ChildKind::PluginHost).unwrap(), r"\\.\pipe\daw_01_5678_plugin_host");
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_は親の_pid_と子の種類を名前に持つ() {
        assert!(endpoint(1234, ChildKind::Audio).unwrap().ends_with("/daw_01_1234_audio.sock"));
        assert!(endpoint(5678, ChildKind::PluginHost).unwrap().ends_with("/daw_01_5678_plugin_host.sock"));
    }

    /// bind → connect → accept で双方向に流れ、同じ endpoint を作り直せる (子の respawn)。
    #[tokio::test]
    async fn 繋いで双方向に流れ_作り直せる() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let ep = endpoint(std::process::id(), ChildKind::Audio).unwrap();
        for round in 0u8..2 {
            // Windows: mio は pipe の drop で保留中の overlapped read を取り消すだけで、handle を閉じるのは取り消しの
            // 完了を reactor が受け取ったとき。前の round の pipe が閉じきる前に作り直すと `first_pipe_instance` が
            // ERROR_ACCESS_DENIED で拒むので、reactor を回しながら有界に待つ (本番の respawn は子を退役させて
            // 待ってから作り直すので間が空く)。
            let mut attempts = 0;
            let server = loop {
                match Server::bind(&ep) {
                    Ok(s) => break s,
                    Err(e) if attempts >= 100 => panic!("{e:?}"),
                    Err(_) => {
                        attempts += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                }
            };
            let ep_c = ep.clone();
            let child = tokio::spawn(async move {
                let mut c = connect(&ep_c).await.unwrap();
                c.write_all(&[round]).await.unwrap();
                let mut b = [0u8; 1];
                c.read_exact(&mut b).await.unwrap();
                b[0]
            });
            let mut p = server.accept().await.unwrap();
            let mut b = [0u8; 1];
            p.read_exact(&mut b).await.unwrap();
            assert_eq!(b[0], round);
            p.write_all(&[round + 10]).await.unwrap();
            assert_eq!(child.await.unwrap(), round + 10);
        }
    }
}
