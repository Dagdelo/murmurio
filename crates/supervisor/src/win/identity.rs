use super::*;
use windows::Win32::System::{Com::*, TaskScheduler::*, Variant::VARIANT};

pub(super) struct Descriptor(pub PSECURITY_DESCRIPTOR);
impl Descriptor {
    pub fn new(sddl: &str) -> io::Result<Self> {
        let mut p = null_mut();
        unsafe {
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut p,
                null_mut(),
            ))?;
        }
        Ok(Self(p))
    }
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(super) fn secure_self(account: &str, peer: &str, terminate: bool) -> io::Result<()> {
    let mask = PROCESS_QUERY_LIMITED_INFORMATION
        | PROCESS_SYNCHRONIZE
        | (u32::from(terminate) * PROCESS_TERMINATE);
    let sd = Descriptor::new(&format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{account})(A;;0x{mask:x};;;{peer})"
    ))?;
    unsafe {
        check(SetKernelObjectSecurity(
            GetCurrentProcess(),
            DACL_SECURITY_INFORMATION,
            sd.0,
        ))
    }
}

pub(super) fn process_session(pid: u32) -> io::Result<u32> {
    let mut session = 0;
    unsafe {
        check(ProcessIdToSessionId(pid, &mut session))?;
    }
    require(session != 0 && session != u32::MAX)?;
    Ok(session)
}

pub(super) fn console_active(session: u32) -> bool {
    session != 0 && session != u32::MAX && unsafe { WTSGetActiveConsoleSessionId() == session }
}

pub(super) fn lock_state(session: u32) -> io::Result<bool> {
    unsafe {
        require(console_active(session))?;
        let mut buffer = null_mut();
        let mut size = 0;
        check(WTSQuerySessionInformationW(
            null_mut(),
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut size,
        ))?;
        let info = (size as usize >= size_of::<WTSINFOEXW>())
            .then(|| buffer.cast::<WTSINFOEXW>().read_unaligned());
        WTSFreeMemory(buffer.cast());
        let info = info.ok_or(io::ErrorKind::InvalidData)?;
        require(info.Level == 1)?;
        let row = info.Data.WTSInfoExLevel1;
        require(
            row.SessionId == session
                && row.SessionState == WTSActive
                && matches!(row.SessionFlags, 0 | 1),
        )?;
        Ok(row.SessionFlags == 0)
    }
}

fn token_sid(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<String> {
    unsafe {
        let mut n = 0;
        GetTokenInformation(token, class, null_mut(), 0, &mut n);
        require(n > 0 && n < 65536)?;
        let mut buf = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
        let data = buf.as_mut_ptr();
        check(GetTokenInformation(token, class, data.cast(), n, &mut n))?;
        let sid = if class == TokenUser {
            (*data.cast::<TOKEN_USER>()).User.Sid
        } else {
            let group = &*data.cast::<TOKEN_GROUPS>();
            require(group.GroupCount == 1)?;
            group.Groups[0].Sid
        };
        let mut raw = null_mut();
        check(ConvertSidToStringSidW(sid, &mut raw))?;
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
        LocalFree(raw.cast());
        Ok(sid)
    }
}

fn client_logon(pipe: HANDLE, owner: &str) -> io::Result<String> {
    unsafe {
        let mut raw = null_mut();
        check(ImpersonateNamedPipeClient(pipe))?;
        let result = check(OpenThreadToken(
            GetCurrentThread(),
            TOKEN_QUERY,
            1,
            &mut raw,
        ));
        if RevertToSelf() == 0 {
            std::process::abort();
        }
        result?;
        let token = owned(raw)?;
        require(token_sid(token.as_raw_handle(), TokenUser)? == owner)?;
        token_sid(token.as_raw_handle(), TokenLogonSid)
    }
}

pub(super) fn creation(handle: HANDLE) -> io::Result<u64> {
    let mut times = [FILETIME::default(); 4];
    unsafe {
        check(GetProcessTimes(
            handle,
            &mut times[0],
            &mut times[1],
            &mut times[2],
            &mut times[3],
        ))?;
    }
    Ok(((times[0].dwHighDateTime as u64) << 32) | times[0].dwLowDateTime as u64)
}

pub(super) struct Process {
    pub handle: OwnedHandle,
    pub pid: u32,
    pub created: u64,
}
impl Process {
    pub fn open(pid: u32, image: &str, terminate: bool) -> io::Result<Self> {
        unsafe {
            let flags = PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_SYNCHRONIZE
                | (u32::from(terminate) * PROCESS_TERMINATE);
            let handle = owned(OpenProcess(flags, 0, pid))?;
            let mut path = vec![0u16; 32768];
            let mut n = path.len() as u32;
            check(QueryFullProcessImageNameW(
                handle.as_raw_handle(),
                0,
                path.as_mut_ptr(),
                &mut n,
            ))?;
            let image_path = String::from_utf16_lossy(&path[..n as usize]);
            require(image_path.eq_ignore_ascii_case(&sibling(image)?.to_string_lossy()))?;
            let created = creation(handle.as_raw_handle())?;
            let process = Self {
                handle,
                pid,
                created,
            };
            require(!process.exited(0)?)?;
            Ok(process)
        }
    }

    pub fn exited(&self, ms: u32) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn terminate_guard(&self) -> io::Result<()> {
        if !self.exited(0)? {
            unsafe {
                check(TerminateProcess(self.handle.as_raw_handle(), 1))?;
            }
        }
        require(self.exited(450)?)
    }
}

pub(super) fn authenticate(
    pipe: HANDLE,
    config: &Install,
    session: u32,
    expected: Option<(&Process, &str)>,
) -> io::Result<(Process, String)> {
    let mut pid = 0;
    let mut actual = 0;
    unsafe {
        check(GetNamedPipeClientProcessId(pipe, &mut pid))?;
        check(GetNamedPipeClientSessionId(pipe, &mut actual))?;
    }
    require(actual == session && console_active(actual))?;
    let logon = client_logon(pipe, &config.owner_sid)?;
    let process = if let Some((child, sid)) = expected {
        require(pid == child.pid && sid == logon && !child.exited(0)?)?;
        let process = Process::open(pid, "murmurio-engine.exe", false)?;
        require(process.created == child.created)?;
        process
    } else {
        let process = Process::open(pid, "murmurio-agent.exe", true)?;
        require(task_instance(None).map_err(io::Error::other)? == Some(pid))?;
        process
    };
    require(console_active(session))?;
    Ok((process, logon))
}

pub(super) fn task_instance(stop: Option<u32>) -> windows::core::Result<Option<u32>> {
    unsafe {
        let scheduler: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        scheduler.Connect(&empty, &empty, &empty, &empty)?;
        let task = scheduler
            .GetFolder(&"\\".into())?
            .GetTask(&"MurmurIO Agent".into())?;
        let instances = task.GetInstances(0)?;
        if instances.Count()? != 1 {
            return Ok(None);
        }
        let instance = instances.get_Item(&VARIANT::from(1i32))?;
        let pid = instance.EnginePID()?;
        if stop == Some(pid) {
            instance.Stop()?;
        }
        Ok(Some(pid))
    }
}

pub(super) fn service_process(pipe: HANDLE) -> io::Result<Process> {
    unsafe {
        let mut pid = 0;
        check(GetNamedPipeServerProcessId(pipe, &mut pid))?;
        let process = Process::open(pid, "murmurio-service.exe", false)?;
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return Err(io::Error::last_os_error());
        }
        let svc = OpenServiceW(manager, wide(SERVICE).as_ptr(), SERVICE_QUERY_STATUS);
        CloseServiceHandle(manager);
        if svc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut n = 0;
        let result = check(QueryServiceStatusEx(
            svc,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            size_of_val(&status) as u32,
            &mut n,
        ));
        CloseServiceHandle(svc);
        result?;
        require(
            status.dwCurrentState == SERVICE_RUNNING
                && status.dwServiceType == SERVICE_WIN32_OWN_PROCESS
                && status.dwProcessId == pid
                && !process.exited(0)?,
        )?;
        Ok(process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_identification_and_partial_frames() -> io::Result<()> {
        unsafe {
            let mut token = null_mut();
            check(OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY,
                &mut token,
            ))?;
            let token = owned(token)?;
            let sid = token_sid(token.as_raw_handle(), TokenUser)?;
            let logon = token_sid(token.as_raw_handle(), TokenLogonSid)?;
            let config = Install {
                owner_sid: sid.clone(),
                service_sid: sid.clone(),
                hostname: String::new(),
            };
            let name = format!(r"\\.\pipe\MurmurIO-test-{}", u128::from_le_bytes(nonce()?));
            let mut server = Pipe::listen(&name, &config, &sid)?;
            assert!(Pipe::listen(&name, &config, &sid).is_err());
            let raw = owned(CreateFileW(
                wide(&name).as_ptr(),
                FILE_READ_DATA | FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            ))?;
            check(SetNamedPipeHandleState(
                raw.as_raw_handle(),
                &PIPE_NOWAIT,
                null(),
                null(),
            ))?;
            assert!(server.accept()?);
            assert!(server.read()?.is_none());
            let mut client = Pipe::new(raw, None);
            let frame = vec![42; 768 * 1024];
            client.send_bytes(frame.clone())?;
            let end = now() + 2000;
            let data = loop {
                client.flush()?;
                if let Some(body) = server.read_bytes()? {
                    break body;
                }
                assert!(now() < end);
            };
            assert_eq!(data, frame);
            assert_eq!(client_logon(server.raw(), &sid)?, logon);
            assert!(client_logon(server.raw(), "S-1-5-18").is_err());
            Ok(())
        }
    }
}
