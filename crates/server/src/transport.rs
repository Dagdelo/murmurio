use anyhow::{Result, ensure};
use axum::Router;
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Semaphore;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    },
};

pub fn bind(port: u16) -> Result<TcpListener> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{
            SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt,
        };
        let yes = 1i32;
        let rc = unsafe {
            setsockopt(
                socket.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&raw const yes).cast(),
                4,
            )
        };
        ensure!(rc == 0, "exclusive bind unavailable");
    }
    socket.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())?;
    socket.listen(32)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

pub fn tls(directory: &Path) -> Result<TlsAcceptor> {
    let cert = fs::read(directory.join("tls-cert.der"))?;
    let hash = fs::read_to_string(directory.join("tls-cert.sha256"))?;
    ensure!(
        hash.trim()
            .eq_ignore_ascii_case(&murmurio_protocol::hex(&Sha256::digest(&cert))),
        "wrong HTTPS identity"
    );
    let key = PrivatePkcs8KeyDer::from(fs::read(directory.join("tls-key.der"))?);
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], key.into())?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

// Count successful response progress, not incoming keepalives. A socket that
// stops consuming private data must release its permit even with HTTP/2.
struct TimedSocket<T> {
    io: T,
    progress: Arc<AtomicBool>,
}

impl<T: AsyncRead + Unpin> AsyncRead for TimedSocket<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TimedSocket<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.io).poll_write(cx, buf);
        if matches!(result,Poll::Ready(Ok(n)) if n>0) {
            self.progress.store(true, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

pub async fn serve(
    listener: TcpListener,
    tls: TlsAcceptor,
    hostname: String,
    app: Router,
) -> Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let capacity = Arc::new(Semaphore::new(32));
    loop {
        let (socket, remote) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                // A client can reset before accept. Resource exhaustion needs a bounded retry.
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::Interrupted
                ) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                continue;
            }
        };
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            continue;
        };
        if !remote.ip().is_loopback() {
            continue;
        }
        let config = tls.clone();
        let expected = hostname.clone();
        let service = TowerToHyperService::new(app.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(5), config.accept(socket)).await
            else {
                return;
            };
            if stream.get_ref().1.server_name() != Some(expected.as_str()) {
                return;
            }
            let mut builder = Builder::new(TokioExecutor::new());
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(8));
            builder.http2().max_concurrent_streams(12);
            let progress = Arc::new(AtomicBool::new(false));
            let io = TimedSocket {
                io: stream,
                progress: progress.clone(),
            };
            let connection = builder.serve_connection(TokioIo::new(io), service);
            tokio::pin!(connection);
            loop {
                tokio::select! {
                    _=&mut connection=>break,
                    _=tokio::time::sleep(Duration::from_secs(20))=>{
                        if !progress.swap(false,Ordering::Relaxed) {break}
                    }
                }
            }
        });
    }
}

#[cfg(windows)]
pub fn installation() -> Result<(String, &'static Path)> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Storage::FileSystem::GetVolumeNameForVolumeMountPointW,
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let decode = |v: &[u16]| String::from_utf16(v.split(|c| *c == 0).next().unwrap_or_default());
    let read = |name: &str| -> Result<String> {
        let mut data = [0u16; 256];
        let mut bytes = size_of_val(&data) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                wide(r"SOFTWARE\MurmurIO").as_ptr(),
                wide(name).as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        ensure!(status == 0, "installation identity missing");
        Ok(decode(&data)?)
    };
    let (drive, data) = match read("RecordDrive")?.as_str() {
        "C" => (r"C:\", Path::new(r"C:\ProgramData\MurmurIO\records")),
        "D" => (r"D:\", Path::new(r"D:\MurmurIO")),
        _ => anyhow::bail!("invalid record volume"),
    };
    for (drive, name) in [(r"C:\", "ControlVolume"), (drive, "RecordVolume")] {
        let mut found = [0u16; 128];
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(wide(drive).as_ptr(), found.as_mut_ptr(), 128)
        };
        ensure!(
            ok != 0 && read(name)?.eq_ignore_ascii_case(&decode(&found)?),
            "data volume changed"
        );
    }
    let image = std::env::current_exe()?;
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(image.with_file_name("install.json"))?)?;
    let hostname = read("Hostname")?;
    ensure!(
        config["hostname"] == hostname && config["owner_sid"] == read("OwnerSid")?,
        "wrong installation"
    );
    let manifest = fs::read(image.with_file_name("manifest.sha256"))?;
    ensure!(
        read("Digest")?.eq_ignore_ascii_case(&murmurio_protocol::hex(&Sha256::digest(manifest))),
        "unverified release"
    );
    Ok((hostname, data))
}

#[cfg(not(windows))]
pub fn installation() -> Result<(String, &'static Path)> {
    anyhow::bail!("Windows service only")
}
