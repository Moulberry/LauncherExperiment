//! Communication between a newly started process and the launcher that is already running
//!
//! Request: argument count (u8), followed by each argument terminated by a NUL byte
//! Reply: exit code (u8), message length (u32, little endian), message (utf-8)

use std::{
    ffi::OsString,
    io,
    pin::Pin,
    task::{Context, Poll},
};

#[cfg(unix)]
use std::path::Path;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub exit_code: u8,
    pub message: String,
}

impl Reply {
    pub fn success(message: String) -> Self {
        Self { exit_code: 0, message }
    }

    pub fn error(message: String) -> Self {
        Self { exit_code: 1, message }
    }

    pub fn print_and_exit(self) -> ! {
        use std::io::Write;

        let message = self.message.trim_end();
        if !message.is_empty() {
            // Not using println, because it panics if the output is closed early
            _ = if self.exit_code == 0 {
                writeln!(std::io::stdout(), "{message}")
            } else {
                writeln!(std::io::stderr(), "{message}")
            };
        }
        std::process::exit(self.exit_code.into())
    }
}

pub async fn write_args(conn: &mut (impl AsyncWrite + Unpin), args: &[OsString]) -> io::Result<()> {
    let argc = u8::try_from(args.len()).map_err(|_| io::Error::other("too many arguments"))?;

    let mut bytes = vec![argc];
    for arg in args {
        bytes.extend(arg.as_encoded_bytes());
        bytes.push(0);
    }
    conn.write_all(&bytes).await?;
    conn.flush().await
}

pub async fn read_args(conn: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<OsString>> {
    let argc = conn.read_u8().await?;

    let mut args = Vec::with_capacity(argc.into());
    for _ in 0..argc {
        let mut buf = Vec::new();
        conn.read_until(b'\0', &mut buf).await?;
        if buf.pop() != Some(0) {
            return Err(io::Error::other("expected last byte to be NUL byte"));
        }
        args.push(unsafe { OsString::from_encoded_bytes_unchecked(buf) });
    }
    Ok(args)
}

pub async fn write_reply(conn: &mut (impl AsyncRead + AsyncWrite + Unpin), reply: &Reply) -> io::Result<()> {
    let length = u32::try_from(reply.message.len()).map_err(|_| io::Error::other("reply is too long"))?;

    let mut bytes = vec![reply.exit_code];
    bytes.extend(length.to_le_bytes());
    bytes.extend(reply.message.as_bytes());
    conn.write_all(&bytes).await?;
    conn.flush().await?;

    // Wait for the other side to close the connection, so that it is able to read the entire reply
    _ = conn.read(&mut [0; 1]).await;
    Ok(())
}

/// Returns `None` if the connection was closed without a (complete) reply
pub async fn read_reply(conn: &mut (impl AsyncRead + Unpin)) -> Option<Reply> {
    let exit_code = conn.read_u8().await.ok()?;
    let length = conn.read_u32_le().await.ok()?;

    let mut message = Vec::new();
    conn.take(length.into()).read_to_end(&mut message).await.ok()?;
    if message.len() != length as usize {
        return None;
    }

    Some(Reply {
        exit_code,
        message: String::from_utf8_lossy(&message).into_owned(),
    })
}

pub struct PlatformListener {
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(windows)]
    pipe_name: std::ffi::OsString,
    #[cfg(windows)]
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
}

pub struct PlatformServerStream {
    #[cfg(unix)]
    stream: tokio::net::UnixStream,
    #[cfg(windows)]
    server: tokio::net::windows::named_pipe::NamedPipeServer,
}

pub struct PlatformClientStream {
    #[cfg(unix)]
    stream: tokio::net::UnixStream,
    #[cfg(windows)]
    client: tokio::net::windows::named_pipe::NamedPipeClient,
}

#[cfg(unix)]
impl PlatformListener {
    pub fn bind(local_path: &Path) -> io::Result<Self> {
        Ok(Self {
            listener: tokio::net::UnixListener::bind(local_path)?,
        })
    }

    pub async fn accept(&mut self) -> io::Result<PlatformServerStream> {
        let (stream, _) = self.listener.accept().await?;
        Ok(PlatformServerStream { stream })
    }
}

#[cfg(windows)]
impl PlatformListener {
    pub fn bind(global_name: &std::ffi::OsStr) -> io::Result<Self> {
        let mut pipe_name = std::ffi::OsString::new();
        pipe_name.push(r"\\.\pipe\");
        pipe_name.push(global_name);

        let pipe = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)?;

        Ok(Self { pipe_name, pipe })
    }

    pub async fn accept(&mut self) -> io::Result<PlatformServerStream> {
        self.pipe.connect().await?;
        let old_pipe = std::mem::replace(
            &mut self.pipe,
            tokio::net::windows::named_pipe::ServerOptions::new().create(&self.pipe_name)?,
        );
        Ok(PlatformServerStream { server: old_pipe })
    }
}

impl PlatformServerStream {
    #[cfg(unix)]
    fn project(self: Pin<&mut Self>) -> Pin<&mut tokio::net::UnixStream> {
        unsafe { self.map_unchecked_mut(|s| &mut s.stream) }
    }

    #[cfg(windows)]
    fn project(self: Pin<&mut Self>) -> Pin<&mut tokio::net::windows::named_pipe::NamedPipeServer> {
        unsafe { self.map_unchecked_mut(|s| &mut s.server) }
    }
}

impl AsyncRead for PlatformServerStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(self.project(), cx, buf)
    }
}

impl AsyncWrite for PlatformServerStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(self.project(), cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(self.project(), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(self.project(), cx)
    }
}

#[cfg(unix)]
impl PlatformClientStream {
    pub async fn connect(local_path: &Path) -> io::Result<Self> {
        Ok(Self {
            stream: tokio::net::UnixStream::connect(local_path).await?,
        })
    }

    fn project(self: Pin<&mut Self>) -> Pin<&mut tokio::net::UnixStream> {
        unsafe { self.map_unchecked_mut(|s| &mut s.stream) }
    }
}

#[cfg(windows)]
impl PlatformClientStream {
    pub async fn connect(global_name: &std::ffi::OsStr) -> io::Result<Self> {
        let mut pipe_name = std::ffi::OsString::new();
        pipe_name.push(r"\\.\pipe\");
        pipe_name.push(global_name);

        let mut read = true;
        loop {
            match tokio::net::windows::named_pipe::ClientOptions::new().read(read).open(&pipe_name) {
                Ok(client) => return Ok(Self { client }),
                Err(e) if e.raw_os_error() == Some(231) => (), // ERROR_PIPE_BUSY
                Err(e) if read && e.raw_os_error() == Some(5) => {
                    // ERROR_ACCESS_DENIED, older versions create a pipe which can only be written to
                    read = false;
                    continue;
                },
                Err(e) => return Err(e),
            }

            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    fn project(self: Pin<&mut Self>) -> Pin<&mut tokio::net::windows::named_pipe::NamedPipeClient> {
        unsafe { self.map_unchecked_mut(|s| &mut s.client) }
    }
}

impl AsyncRead for PlatformClientStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(self.project(), cx, buf)
    }
}

impl AsyncWrite for PlatformClientStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(self.project(), cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(self.project(), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(self.project(), cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn args_and_reply_survive_the_connection() {
        block_on(async {
            let (mut client, server) = tokio::io::duplex(16);
            let args: Vec<OsString> = vec!["pandora".into(), "--run-instance".into(), "".into(), "Wörld 1".into()];
            // Larger than the buffer, so it can't be sent at once
            let reply = Reply::success("instance\n".repeat(1000));

            let client_side = async {
                write_args(&mut client, &args).await.unwrap();
                let reply = read_reply(&mut client).await;
                drop(client);
                reply
            };
            let server_side = async {
                let mut server = tokio::io::BufReader::new(server);
                let args = read_args(&mut server).await.unwrap();
                write_reply(&mut server, &reply).await.unwrap();
                args
            };
            let (received_reply, received_args) = tokio::join!(client_side, server_side);

            assert_eq!(received_args, args);
            assert_eq!(received_reply, Some(reply));
        });
    }

    #[test]
    fn missing_or_incomplete_reply_is_none() {
        block_on(async {
            assert_eq!(read_reply(&mut &b""[..]).await, None);
            assert_eq!(read_reply(&mut &b"\x00\x05\x00"[..]).await, None);
            assert_eq!(read_reply(&mut &b"\x00\x05\x00\x00\x00abc"[..]).await, None);
        });
    }

    #[test]
    fn invalid_args_are_rejected() {
        block_on(async {
            assert!(read_args(&mut &b"\x02one\0two"[..]).await.is_err());
            assert!(write_args(&mut Vec::new(), &vec![OsString::new(); 256]).await.is_err());
        });
    }
}
