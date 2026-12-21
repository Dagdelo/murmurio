use super::*;
use windows_sys::Win32::System::JobObjects::*;

pub struct Worker {
    pub stdin: File,
    pub stdout: File,
    pub(super) job: Job,
}

impl Worker {
    pub fn try_wait(&self) -> io::Result<bool> {
        self.job.exited()
    }
    pub fn kill(&self) -> io::Result<()> {
        self.job.stop()
    }
}

fn pipe() -> io::Result<(File, File)> {
    let (mut r, mut w) = (null_mut(), null_mut());
    unsafe {
        check(CreatePipe(&mut r, &mut w, null(), 0))?;
    }
    Ok((owned(r)?.into(), owned(w)?.into()))
}

pub fn spawn_worker(executable: &Path, args: &[String]) -> io::Result<Worker> {
    let (input, stdin) = pipe()?;
    let (stdout, output) = pipe()?;
    let error = File::options().write(true).open("NUL")?;
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        error.as_raw_handle(),
    ];
    let job = Job::launch(executable, args, &handles, None)?;
    Ok(Worker { stdin, stdout, job })
}

fn quote(arg: &str) -> io::Result<String> {
    require(!arg.contains('\0'))?;
    let mut quoted = String::from("\"");
    let mut slash = 0;
    for c in arg.chars() {
        if c == '\\' {
            slash += 1;
            continue;
        }
        let escape = c == '"';
        quoted.push_str(&"\\".repeat(if escape { slash * 2 + 1 } else { slash }));
        quoted.push(c);
        slash = 0;
    }
    quoted.push_str(&"\\".repeat(slash * 2));
    quoted.push('"');
    Ok(quoted)
}

pub(super) struct Job {
    handle: OwnedHandle,
    pub process: OwnedHandle,
    pub pid: u32,
}

impl Job {
    pub fn engine(config: &Install) -> io::Result<Self> {
        let descriptor = Descriptor::new(&format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{})(A;;0x101000;;;{})",
            config.owner_sid, config.service_sid
        ))?;
        Self::launch(
            &sibling("murmurio-engine.exe")?,
            &["--supervised".into()],
            &[],
            Some(descriptor),
        )
    }

    fn launch(
        image: &Path,
        args: &[String],
        stdio: &[HANDLE],
        descriptor: Option<Descriptor>,
    ) -> io::Result<Self> {
        require(image.is_absolute() && (stdio.is_empty() || stdio.len() == 3))?;
        let mut command = quote(image.to_str().ok_or(io::ErrorKind::InvalidInput)?)?;
        for arg in args {
            command.push(' ');
            command.push_str(&quote(arg)?);
        }
        let cwd = image.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let attributes = descriptor.as_ref().map(Descriptor::attributes);
        let mut environment = Vec::new();
        for key in ["SystemRoot", "TEMP", "TMP", "windir"] {
            let Some(value) = std::env::var_os(key) else {
                continue;
            };
            environment.extend(format!("{key}=").encode_utf16());
            environment.extend(wide(value));
        }
        require(!environment.is_empty())?;
        environment.push(0);
        unsafe {
            let handle = owned(CreateJobObjectW(null(), null()))?;
            let raw_job = handle.as_raw_handle();
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check(SetInformationJobObject(
                raw_job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as _,
            ))?;
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of_val(&startup) as _;
            let count = if stdio.is_empty() { 1 } else { 2 };
            let mut bytes = 0;
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes);
            require(bytes > 0)?;
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = storage.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(
                list, count, 0, &mut bytes,
            ))?;
            startup.lpAttributeList = list;
            let mut info = PROCESS_INFORMATION::default();
            let create = (|| {
                check(UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_JOB_LIST as _,
                    (&raw const raw_job).cast(),
                    size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                ))?;
                if let &[stdin, stdout, stderr] = stdio {
                    for &h in stdio {
                        check(SetHandleInformation(
                            h,
                            HANDLE_FLAG_INHERIT,
                            HANDLE_FLAG_INHERIT,
                        ))?;
                    }
                    check(UpdateProcThreadAttribute(
                        list,
                        0,
                        PROC_THREAD_ATTRIBUTE_HANDLE_LIST as _,
                        stdio.as_ptr().cast(),
                        size_of_val(stdio),
                        null_mut(),
                        null(),
                    ))?;
                    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                    startup.StartupInfo.hStdInput = stdin;
                    startup.StartupInfo.hStdOutput = stdout;
                    startup.StartupInfo.hStdError = stderr;
                }
                check(CreateProcessW(
                    wide(image).as_ptr(),
                    wide(command).as_mut_ptr(),
                    attributes.as_ref().map_or(null(), |a| a),
                    null(),
                    i32::from(!stdio.is_empty()),
                    CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | EXTENDED_STARTUPINFO_PRESENT
                        | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    wide(cwd).as_ptr(),
                    &startup.StartupInfo,
                    &mut info,
                ))
            })();
            DeleteProcThreadAttributeList(list);
            create?;
            let process = owned(info.hProcess)?;
            let thread = owned(info.hThread)?;
            let mut member = 0;
            check(IsProcessInJob(
                process.as_raw_handle(),
                raw_job,
                &mut member,
            ))?;
            require(member != 0 && ResumeThread(thread.as_raw_handle()) == 1)?;
            Ok(Self {
                handle,
                process,
                pid: info.dwProcessId,
            })
        }
    }

    pub fn exited(&self) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn stop(&self) -> io::Result<()> {
        unsafe {
            check(TerminateJobObject(self.handle.as_raw_handle(), 1))?;
            let end = now() + 800;
            loop {
                let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                check(QueryInformationJobObject(
                    self.handle.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of_val(&info) as _,
                    null_mut(),
                ))?;
                if info.ActiveProcesses == 0 && self.exited()? {
                    return Ok(());
                }
                if now() >= end {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                thread::sleep(TICK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_handles_and_stop() -> io::Result<()> {
        use std::io::{Read, Write};
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let mut child = spawn_worker(&system.join("findstr.exe"), &["hello".into()])?;
        child.stdin.write_all(b"hello\r\n")?;
        drop(child.stdin);
        let mut result = String::new();
        child.stdout.read_to_string(&mut result)?;
        assert_eq!(result.trim(), "hello");
        let child = spawn_worker(&system.join("findstr.exe"), &["hello".into()])?;
        assert!(!child.try_wait()?);
        child.kill()?;
        assert!(child.try_wait()?);
        Ok(())
    }

    #[test]
    fn dropping_guard_job_kills_nested_worker() -> io::Result<()> {
        use std::io::{BufRead, BufReader, Write};
        const NAME: &str = "win::job::tests::dropping_guard_job_kills_nested_worker";
        if std::env::args().any(|arg| arg == "__job_child_probe__") {
            assert!(std::env::var_os("PATH").is_none());
            let find = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32\\findstr.exe");
            let worker = spawn_worker(&find, &["text".into()])?;
            writeln!(io::stdout(), "child={}", worker.job.pid)?;
            thread::sleep(Duration::from_secs(5));
            return Ok(());
        }
        let guard = spawn_worker(
            &std::env::current_exe()?,
            &[
                "--exact".into(),
                NAME.into(),
                "--nocapture".into(),
                "--skip".into(),
                "__job_child_probe__".into(),
            ],
        )?;
        let read = BufReader::new(guard.stdout.try_clone()?);
        let pid = read
            .lines()
            .find_map(|line| line.ok()?.split_once("child=")?.1.parse::<u32>().ok())
            .expect("nested worker PID");
        let worker = owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) })?;
        assert_eq!(
            unsafe { WaitForSingleObject(worker.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        drop(guard);
        assert_eq!(
            unsafe { WaitForSingleObject(worker.as_raw_handle(), 1500) },
            WAIT_OBJECT_0
        );
        Ok(())
    }

    #[test]
    fn quotes_backslash_and_embedded_quotes() {
        assert_eq!(quote("a b\\").unwrap(), "\"a b\\\\\"");
        assert_eq!(quote("a\"b").unwrap(), "\"a\\\"b\"");
        assert!(quote("a\0b").is_err());
    }
}
