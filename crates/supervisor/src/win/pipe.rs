use super::*;
use std::collections::VecDeque;

pub(super) const GUARD: &str = r"\\.\pipe\MurmurIO-v1-owner";
pub(super) const CONTROL: &str = r"\\.\pipe\MurmurIO-v1-engine";
pub(super) const DATA: &str = r"\\.\pipe\MurmurIO-v1-data";
const RIGHTS: u32 = FILE_READ_DATA | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE;

pub(super) struct Pipe {
    handle: OwnedHandle,
    server: Option<Process>,
    connected: bool,
    input: Vec<u8>,
    output: VecDeque<Vec<u8>>,
    offset: usize,
}

impl Pipe {
    pub(super) fn new(handle: OwnedHandle, server: Option<Process>) -> Self {
        Self {
            handle,
            connected: server.is_some(),
            server,
            input: Vec::new(),
            output: VecDeque::new(),
            offset: 0,
        }
    }

    pub fn listen(name: &str, config: &Install, client: &str) -> io::Result<Self> {
        let descriptor = Descriptor::new(&format!(
            "D:P(A;;GA;;;{})(A;;0x{RIGHTS:x};;;{client})",
            config.service_sid
        ))?;
        let handle = owned(unsafe {
            CreateNamedPipeW(
                wide(name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                262144,
                262144,
                0,
                &descriptor.attributes(),
            )
        })?;
        Ok(Self::new(handle, None))
    }

    pub fn connect(name: &str) -> io::Result<Self> {
        let handle = owned(unsafe {
            CreateFileW(
                wide(name).as_ptr(),
                RIGHTS,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        })?;
        let server = service_process(handle.as_raw_handle())?;
        unsafe {
            check(SetNamedPipeHandleState(
                handle.as_raw_handle(),
                &PIPE_NOWAIT,
                null(),
                null(),
            ))?;
        }
        Ok(Self::new(handle, Some(server)))
    }

    pub fn accept(&mut self) -> io::Result<bool> {
        if !self.connected {
            unsafe {
                if ConnectNamedPipe(self.raw(), null_mut()) == 0 {
                    match GetLastError() {
                        ERROR_PIPE_LISTENING => return Ok(false),
                        ERROR_PIPE_CONNECTED => {}
                        _ => return Err(io::Error::last_os_error()),
                    }
                }
            }
            self.connected = true;
        }
        Ok(true)
    }

    pub fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    pub fn send(&mut self, wire: Wire) -> io::Result<()> {
        self.send_bytes(serde_json::to_vec(&wire)?)
    }

    pub fn send_bytes(&mut self, body: Vec<u8>) -> io::Result<()> {
        require(!body.is_empty() && body.len() <= LIMIT && self.output.len() < 8)?;
        let mut frame = Vec::with_capacity(body.len() + 4);
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend(body);
        self.output.push_back(frame);
        self.flush()
    }

    pub fn flush(&mut self) -> io::Result<()> {
        while let Some(frame) = self.output.front() {
            let tail = &frame[self.offset..];
            let mut n = 0;
            unsafe {
                check(WriteFile(
                    self.raw(),
                    tail.as_ptr(),
                    tail.len().min(65536) as _,
                    &mut n,
                    null_mut(),
                ))?;
            }
            self.offset += n as usize;
            if self.offset < frame.len() {
                break;
            }
            self.offset = 0;
            self.output.pop_front();
        }
        Ok(())
    }

    pub fn read_bytes(&mut self) -> io::Result<Option<Vec<u8>>> {
        if let Some(server) = &self.server {
            require(!server.exited(0)?)?;
        }
        self.flush()?;
        if frame_len(&self.input)?.is_none() {
            let mut buf = [0u8; 65536];
            let mut read = 0;
            unsafe {
                if ReadFile(
                    self.raw(),
                    buf.as_mut_ptr(),
                    buf.len() as _,
                    &mut read,
                    null_mut(),
                ) == 0
                {
                    if GetLastError() == ERROR_NO_DATA {
                        return Ok(None);
                    }
                    return Err(io::Error::last_os_error());
                }
            }
            self.input.extend_from_slice(&buf[..read as usize]);
        }
        let Some(n) = frame_len(&self.input)? else {
            return Ok(None);
        };
        let mut frame = self.input.drain(..n + 4);
        Ok(Some(frame.by_ref().skip(4).collect()))
    }

    pub fn read(&mut self) -> io::Result<Option<Wire>> {
        self.read_bytes()?
            .map(|v| serde_json::from_slice(&v).map_err(Into::into))
            .transpose()
    }

    pub fn hello(&mut self, session: u32, boot: Nonce, rearm: bool) -> io::Result<()> {
        self.send(Wire::Hello {
            version: 1,
            build: BUILD.into(),
            session,
            boot,
            rearm,
        })
    }

    pub fn accept_hello(&mut self) -> io::Result<Option<(u32, Nonce, bool)>> {
        if !self.accept()? {
            return Ok(None);
        }
        let Some(msg) = self.read()? else {
            return Ok(None);
        };
        let Wire::Hello {
            version: 1,
            build,
            session,
            boot,
            rearm,
        } = msg
        else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        require(build == BUILD)?;
        Ok(Some((session, boot, rearm)))
    }
}
