//! The server's client: connecting, starting it (`ensure_server`), stopping it, closing a pane

use std::io::{self, ErrorKind};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nix::sys::socket::{getsockopt, sockopt};
use rustix::process::{Pid, Signal};

use crate::binaries::{BUILD, Binary};
use crate::id::FlowId;
use crate::launch::{pane, worktree};
use crate::private;
use crate::proto::{self, ClientMsg, PROTOCOL_VERSION, Peer, Role, ServerMsg};
use crate::registry;
use crate::server_log;
use crate::store::Store;

/// How long a new server gets to start listening.
const START_WAIT: Duration = Duration::from_secs(2);
/// How long the server gets to answer a hello.
const HELLO_WAIT: Duration = Duration::from_secs(5);
/// How long a stopped server gets to close its panes (3.5 s) and exit before SIGKILL.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long a killed server gets to stop listening.
const KILL_WAIT: Duration = Duration::from_secs(1);

/// What became of a flow's pane when `saaio remove` or `saaio clear` asked the server to close it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    Closed,
    NoServer,
    NoPane,
    TimedOut,
}

/// One connection to the session server.
#[derive(Debug)]
pub struct Client {
    stream: UnixStream,
    server: Binary,
}

impl Client {
    /// Connects and says hello; None when no server listens; Err when it refuses (another
    /// protocol version), naming the server's pid, this binary and `saaio --stop`.
    pub fn connect(socket: &Path, role: Role) -> Result<Option<Client>> {
        let Some(mut stream) = dial(socket)? else {
            return Ok(None);
        };
        // Before the hello: macOS refuses socket options once a refusing server hung up.
        let pid = peer_pid(&stream).ok();
        let server = match hello(&mut stream, role)? {
            Answer::Welcome(server) => server,
            Answer::Refused(reason) => bail!("{reason}. {}", another_saaio(pid)),
        };
        // macOS refuses socket options once the server hung up (EINVAL); the next recv says so.
        let _ = stream.set_read_timeout(None);
        Ok(Some(Client { stream, server }))
    }

    /// The server's build and binary, from its Welcome.
    pub fn server(&self) -> &Binary {
        &self.server
    }

    pub fn send(&mut self, message: &ClientMsg) -> Result<(), proto::Error> {
        proto::write_msg(&mut self.stream, message)
    }

    /// The next server message; None when the server closed the connection.
    pub fn recv(&mut self) -> Result<Option<ServerMsg>, proto::Error> {
        proto::read_msg(&mut self.stream)
    }

    /// A second handle on the same socket, so one thread reads while another writes.
    pub fn try_clone(&self) -> Result<Client> {
        Ok(Client {
            stream: self.stream.try_clone()?,
            server: self.server.clone(),
        })
    }
}

/// A server that listens on a socket: its pid, and its binary unless it refused (an earlier
/// protocol).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub pid: u32,
    pub server: Option<Binary>,
}

/// Connects as Control to read who listens; None when no server does.
pub fn running(socket: &Path) -> Result<Option<Running>> {
    let Some(mut stream) = dial(socket)? else {
        return Ok(None);
    };
    let pid = peer_pid(&stream).with_context(|| {
        format!(
            "could not tell which process listens on {}",
            socket.display()
        )
    })?;
    let server = match hello(&mut stream, Role::Control)? {
        Answer::Welcome(server) => Some(server),
        Answer::Refused(_) => None,
    };
    Ok(Some(Running {
        pid: pid.as_raw_nonzero().get().unsigned_abs(),
        server,
    }))
}

/// What the server said to a hello.
enum Answer {
    Welcome(Binary),
    /// It speaks another protocol, and why.
    Refused(String),
}

/// Says hello on `stream`: Err only when the exchange itself failed.
fn hello(stream: &mut UnixStream, role: Role) -> Result<Answer> {
    stream.set_read_timeout(Some(HELLO_WAIT))?;
    proto::write_msg(
        stream,
        &ClientMsg::Hello {
            version: PROTOCOL_VERSION,
            role,
            peer: this_process(),
        },
    )?;
    match proto::read_msg::<_, ServerMsg>(stream).context("the saaio server did not answer")? {
        Some(ServerMsg::Welcome { server, .. }) => Ok(Answer::Welcome(server)),
        Some(ServerMsg::Refused { reason }) => Ok(Answer::Refused(reason)),
        Some(other) => bail!("the saaio server answered {other:?} instead of a welcome"),
        None => bail!("the saaio server closed the connection"),
    }
}

/// `The saaio server (pid 4321) is another saaio than this one (saaio 0.2.0 (abc1234),
/// /usr/local/bin/saaio): run `saaio --stop`, then start saaio again; unfinished flows resume`.
fn another_saaio(pid: Option<Pid>) -> String {
    let server = match pid {
        Some(pid) => format!("The saaio server (pid {pid})"),
        None => "The saaio server".to_string(),
    };
    let this = match Binary::this() {
        Ok(this) => format!("saaio {}, {}", this.build, this.exe.display()),
        Err(_) => format!("saaio {BUILD}"),
    };
    format!(
        "{server} is another saaio than this one ({this}): run `saaio --stop`, then start saaio again; unfinished flows resume"
    )
}

/// This process as a Peer: its pid, current folder (empty when it cannot be read) and BUILD.
fn this_process() -> Peer {
    Peer {
        pid: std::process::id(),
        cwd: std::env::current_dir().unwrap_or_default(),
        build: BUILD.to_string(),
    }
}

/// None when no server listens on `socket`; Err when its folder is not this user's alone, or a
/// process of another user listens on it.
fn dial(socket: &Path) -> Result<Option<UnixStream>> {
    match std::fs::symlink_metadata(socket) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    if let Some(dir) = socket.parent() {
        private::verify_dir(dir)
            .context("saaio connects to its server only in a private folder")?;
    }
    match UnixStream::connect(socket) {
        Ok(stream) => {
            let uid = proto::peer_uid(&stream)
                .with_context(|| format!("could not tell who listens on {}", socket.display()))?;
            let mine = rustix::process::getuid().as_raw();
            if uid != mine {
                bail!(
                    "a process of uid {uid}, not this user (uid {mine}), listens on {}",
                    socket.display()
                );
            }
            Ok(Some(stream))
        }
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("could not connect to {}", socket.display()))
        }
    }
}

/// Stops the server on `socket` with SIGTERM, SIGKILL when it still listens after STOP_WAIT;
/// false when none runs. A signal, not a message, so it stops a server of any protocol version.
/// Each step goes into server.log, as the server cannot log a SIGKILL or who sent it.
pub fn stop_server(socket: &Path, clock: fn() -> u64) -> Result<bool> {
    let Some(stream) = dial(socket)? else {
        return Ok(false);
    };
    let pid = peer_pid(&stream).with_context(|| {
        format!(
            "could not tell which process listens on {}",
            socket.display()
        )
    })?;
    drop(stream);
    let log = server_log::path(socket);
    // A log that cannot be written never keeps the server from stopping.
    let note = |text: String| {
        let _ = server_log::append(&log, clock(), &text);
    };
    note(format!(
        "saaio --stop (saaio {BUILD}) sends SIGTERM to pid {pid}"
    ));
    for (signal, wait) in [(Signal::TERM, STOP_WAIT), (Signal::KILL, KILL_WAIT)] {
        if signal == Signal::KILL {
            note(format!(
                "pid {pid} still listens after {} s; sends SIGKILL",
                STOP_WAIT.as_secs()
            ));
        }
        // A pid that already exited fails with ESRCH: it stops listening all the same.
        let _ = rustix::process::kill_process(pid, signal);
        if stops_listening(socket, wait) {
            return Ok(true);
        }
    }
    note(format!("pid {pid} did not stop"));
    bail!("the saaio server (pid {pid}) did not stop")
}

fn stops_listening(socket: &Path, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while UnixStream::connect(socket).is_ok() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

/// The pid of the process at the other end of a Unix socket.
#[cfg(target_os = "macos")]
fn peer_pid(stream: &UnixStream) -> io::Result<Pid> {
    let pid = getsockopt(stream, sockopt::LocalPeerPid)?;
    seen_pid(pid)
}

/// The pid of the process at the other end of a Unix socket. Read through nix, not rustix:
/// rustix's UCred cannot hold the pid 0 Linux gives for a peer in a pid namespace this process
/// cannot see.
#[cfg(target_os = "linux")]
fn peer_pid(stream: &UnixStream) -> io::Result<Pid> {
    let cred = getsockopt(stream, sockopt::PeerCredentials)?;
    seen_pid(cred.pid())
}

/// The peer pid the kernel gave, refused when it is 0: a process outside this pid namespace, which
/// a signal to 0 would never reach (it goes to this process group instead).
fn seen_pid(raw: i32) -> io::Result<Pid> {
    (raw > 0)
        .then(|| Pid::from_raw(raw))
        .flatten()
        .ok_or_else(|| io::Error::other("the process at the other end is not visible from here"))
}

/// Asks a running server to end a flow's pane and waits for it; the outcome when there is no server or no pane.
pub fn close_flow(socket: &Path, id: FlowId, timeout: Duration) -> Result<Closing> {
    let Some(mut client) = Client::connect(socket, Role::Control)? else {
        return Ok(Closing::NoServer);
    };
    client.send(&ClientMsg::CloseFlow(id))?;
    let deadline = Instant::now() + timeout;
    loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(Closing::TimedOut);
        };
        client.stream.set_read_timeout(Some(left))?;
        match client.recv() {
            Ok(Some(ServerMsg::Closed(closed))) if closed == id => return Ok(Closing::Closed),
            Ok(Some(ServerMsg::NotOpen(open))) if open == id => return Ok(Closing::NoPane),
            Ok(Some(_)) => {}
            Ok(None) => return Ok(Closing::Closed),
            Err(error) if error.timed_out() => return Ok(Closing::TimedOut),
            Err(error) => return Err(error.into()),
        }
    }
}

/// Unix sockets paths must be shorter than this (104 bytes on macOS, 108 on Linux).
const SOCKET_PATH_LIMIT: usize = 100;

/// <store root>/server.sock; when that is too long, <dir>/saaio-<uid>/<hash of the root>.sock in
/// the first of `temp` ($XDG_RUNTIME_DIR, $TMPDIR; empty and relative ones skipped), else /tmp,
/// where it fits.
pub fn socket_path(store: &Store, temp: &[PathBuf]) -> PathBuf {
    let root = store.root();
    let near = root.join("server.sock");
    if fits(&near) {
        return near;
    }
    temp.iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| private_socket(root, dir))
        .find(|socket| fits(socket))
        .unwrap_or_else(|| private_socket(root, Path::new("/tmp")))
}

/// Where saaio 0.1.0 put the socket of a store whose own path is too long: /tmp/saaio-<uid>/.
pub fn earlier_socket(store: &Store) -> Option<PathBuf> {
    let root = store.root();
    (!fits(&root.join("server.sock"))).then(|| private_socket(root, Path::new("/tmp")))
}

/// Err when a server of saaio 0.1.0 still listens at `earlier`, where it put a long store's
/// socket: a second server on the same store would open every session twice.
pub fn refuse_earlier(earlier: &Path) -> Result<()> {
    if matches!(dial(earlier), Ok(Some(_))) {
        bail!(
            "a saaio server of an earlier version still runs on {}; run `saaio --stop` and start saaio again",
            earlier.display()
        );
    }
    Ok(())
}

fn fits(socket: &Path) -> bool {
    socket.as_os_str().len() < SOCKET_PATH_LIMIT
}

fn private_socket(root: &Path, dir: &Path) -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    dir.join(format!("saaio-{uid}")).join(format!(
        "{:016x}.sock",
        registry::fnv1a(root.as_os_str().as_encoded_bytes())
    ))
}

/// `<exe> server` with `env` and without the hook variables, SAAIO_MASTER or SAAIO_PROOF of the session
/// it starts from, so a saaio ui opened inside a worker or the master gives its panes none of that identity.
fn server_command(exe: &Path, env: &[(String, String)]) -> Command {
    let mut command = Command::new(exe);
    command.arg("server");
    for var in worktree::HOOK_VARS
        .iter()
        .chain(&[pane::MASTER_ENV, pane::PROOF_ENV])
    {
        command.env_remove(var);
    }
    command.envs(env.iter().map(|(key, value)| (key, value)));
    command
}

/// Starts `<exe> server` in its own session with output to server.log unless one listens, copying a
/// log past server_log::CAP to server.log.1 first; waits up to 2 s for the socket. Creates the
/// socket's folder 0700 first, and closes one already there.
pub fn ensure_server(socket: &Path, exe: &Path, env: &[(String, String)]) -> Result<()> {
    if let Some(dir) = socket.parent() {
        private::create_dir(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    if dial(socket)?.is_some() {
        return Ok(());
    }
    let log_path = server_log::path(socket);
    let log = server_log::open(&log_path, server_log::CAP)
        .with_context(|| format!("could not open {}", log_path.display()))?;
    let mut command = server_command(exe, env);
    command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    command
        .spawn()
        .with_context(|| format!("could not start {} server", exe.display()))?;
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        if UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    bail!("saaio server did not start, see {}", log_path.display())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use tempfile::TempDir;

    use super::*;

    /// A folder of this user closed to others, as saaio makes the one its socket is in.
    fn private_dir() -> TempDir {
        let dir = TempDir::new().unwrap();
        private::create_dir(dir.path()).unwrap();
        dir
    }

    #[test]
    fn starts_the_server_without_the_identity_of_the_session_it_starts_from() {
        let command = server_command(
            Path::new("/bin/saaio"),
            &[("SAAIO_HOME".to_string(), "/state".to_string())],
        );

        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for var in [
            "SAAIO_FLOW_ID",
            "SAAIO_FLOW_NAME",
            "SAAIO_SLOT",
            "SAAIO_WORKTREE",
            "SAAIO_REPO",
        ] {
            assert!(envs.contains(&(var.to_string(), None)), "{var}: {envs:?}");
        }
        assert!(envs.contains(&("SAAIO_HOME".to_string(), Some("/state".to_string()))));
    }

    #[test]
    fn knows_the_process_at_the_other_end_of_a_socket() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("server.sock");
        let _listener = UnixListener::bind(&socket).unwrap();

        let stream = UnixStream::connect(&socket).unwrap();

        let pid = peer_pid(&stream).unwrap();
        assert_eq!(
            pid,
            Pid::from_raw(i32::try_from(std::process::id()).unwrap()).unwrap()
        );
    }

    #[test]
    fn refuses_a_peer_pid_of_0_from_another_pid_namespace() {
        assert_eq!(
            seen_pid(0).unwrap_err().to_string(),
            "the process at the other end is not visible from here"
        );
        assert_eq!(seen_pid(42).unwrap(), Pid::from_raw(42).unwrap());
    }

    /// Answers one hello with `reply`, then keeps the connection open until dropped.
    fn fake_server(socket: &Path, reply: ServerMsg) -> thread::JoinHandle<Option<ClientMsg>> {
        let listener = UnixListener::bind(socket).unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = proto::read_msg::<_, ClientMsg>(&mut stream).unwrap();
            proto::write_msg(&mut stream, &reply).unwrap();
            hello
        })
    }

    #[test]
    fn says_hello_and_is_welcomed() {
        let dir = private_dir();
        let socket = dir.path().join("server.sock");
        let binary = Binary {
            exe: "/opt/saaio/bin/saaio".into(),
            build: "0.2.0 (abc1234)".into(),
        };
        let server = fake_server(
            &socket,
            ServerMsg::Welcome {
                version: PROTOCOL_VERSION,
                server: binary.clone(),
            },
        );

        let client = Client::connect(&socket, Role::Control).unwrap();

        assert_eq!(client.unwrap().server(), &binary);
        assert_eq!(
            server.join().unwrap(),
            Some(ClientMsg::Hello {
                version: PROTOCOL_VERSION,
                role: Role::Control,
                peer: this_process(),
            })
        );
    }

    #[test]
    fn passes_on_a_refusal_and_finds_no_server_where_none_listens() {
        let dir = private_dir();
        let socket = dir.path().join("server.sock");
        let server = fake_server(
            &socket,
            ServerMsg::Refused {
                reason: "saaio server runs protocol 9".into(),
            },
        );

        let error = Client::connect(&socket, Role::Control).err().unwrap();

        let this = Binary::this().unwrap();
        assert_eq!(
            error.to_string(),
            format!(
                "saaio server runs protocol 9. The saaio server (pid {}) is another saaio than this one (saaio {BUILD}, {}): run `saaio --stop`, then start saaio again; unfinished flows resume",
                std::process::id(),
                this.exe.display()
            )
        );
        server.join().unwrap();
        assert!(
            Client::connect(&dir.path().join("none.sock"), Role::Control)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reads_who_listens_and_whether_it_speaks_this_protocol() {
        let dir = private_dir();
        let socket = dir.path().join("server.sock");
        let binary = Binary {
            exe: "/opt/saaio/bin/saaio".into(),
            build: "0.2.0 (abc1234)".into(),
        };
        let server = fake_server(
            &socket,
            ServerMsg::Welcome {
                version: PROTOCOL_VERSION,
                server: binary.clone(),
            },
        );

        let found = running(&socket).unwrap();

        assert_eq!(
            found,
            Some(Running {
                pid: std::process::id(),
                server: Some(binary),
            })
        );
        assert!(matches!(
            server.join().unwrap(),
            Some(ClientMsg::Hello {
                role: Role::Control,
                ..
            })
        ));
        assert_eq!(running(&dir.path().join("none.sock")).unwrap(), None);
    }

    #[test]
    fn reads_who_listens_when_it_refuses_this_protocol() {
        let dir = private_dir();
        let socket = dir.path().join("server.sock");
        let server = fake_server(
            &socket,
            ServerMsg::Refused {
                reason: "saaio server runs protocol 9".into(),
            },
        );

        let found = running(&socket).unwrap();

        assert_eq!(
            found,
            Some(Running {
                pid: std::process::id(),
                server: None,
            })
        );
        server.join().unwrap();
    }

    #[test]
    fn a_server_of_protocol_8_runs_without_a_binary() {
        let dir = private_dir();
        let socket = dir.path().join("server.sock");
        // What a 0.1.x server answers a hello of protocol 9.
        let server = fake_server(
            &socket,
            ServerMsg::Refused {
                reason: "saaio server runs protocol 8, this saaio speaks 9".into(),
            },
        );

        let found = running(&socket).unwrap();

        assert_eq!(
            found,
            Some(Running {
                pid: std::process::id(),
                server: None,
            })
        );
        server.join().unwrap();
    }

    #[test]
    fn connects_only_in_a_folder_of_this_user_closed_to_others() {
        let dir = TempDir::new().unwrap();
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        let socket = open.join("server.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();

        let error = Client::connect(&socket, Role::Control).unwrap_err();

        assert!(format!("{error:#}").contains("open to others"), "{error:#}");
        assert!(
            Client::connect(&dir.path().join("missing/server.sock"), Role::Control)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn copies_a_full_log_aside_before_it_starts_a_server() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("server.sock");
        let log = dir.path().join("server.log");
        let full = vec![b'x'; usize::try_from(server_log::CAP).unwrap() + 1];
        std::fs::write(&log, &full).unwrap();

        let _ = ensure_server(&socket, Path::new("/usr/bin/true"), &[]);

        assert_eq!(
            std::fs::read(dir.path().join("server.log.1")).unwrap(),
            full
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
    }

    #[test]
    fn leaves_a_running_server_alone_and_names_the_log_when_one_does_not_start() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("server.sock");
        let _listener = UnixListener::bind(&socket).unwrap();

        ensure_server(&socket, Path::new("/no/such/saaio"), &[]).unwrap();

        let silent = dir.path().join("other/server.sock");
        let error = ensure_server(&silent, Path::new("/usr/bin/true"), &[]).unwrap_err();
        assert!(error.to_string().contains("server.log"), "{error}");
        assert!(dir.path().join("other/server.log").exists());
        let mode = std::fs::metadata(dir.path().join("other"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    fn deep() -> Store {
        Store::at(PathBuf::from(format!("/state/{}", "deep/".repeat(30))))
    }

    #[test]
    fn moves_a_socket_whose_path_is_too_long_into_a_private_folder_of_the_runtime_dir() {
        let uid = rustix::process::getuid().as_raw();
        let runtime = PathBuf::from("/run/user/501");
        let tmpdir = PathBuf::from("/var/folders/wm/h3q0/T");

        let socket = socket_path(&deep(), &[runtime.clone(), tmpdir.clone()]);

        assert!(fits(&socket), "{}", socket.display());
        assert_eq!(
            socket.parent().unwrap(),
            runtime.join(format!("saaio-{uid}"))
        );
        assert_eq!(socket, socket_path(&deep(), std::slice::from_ref(&runtime)));
        let other = Store::at(deep().root().join("other"));
        assert_ne!(socket, socket_path(&other, &[runtime]));
        assert!(
            socket_path(
                &deep(),
                &[PathBuf::new(), "relative".into(), tmpdir.clone()]
            )
            .starts_with(&tmpdir)
        );
    }

    #[test]
    fn falls_back_to_tmp_when_no_runtime_dir_fits() {
        let uid = rustix::process::getuid().as_raw();
        let long = PathBuf::from(format!("/{}", "t".repeat(90)));

        let socket = socket_path(&deep(), &[long]);

        assert_eq!(
            socket.parent().unwrap(),
            Path::new(&format!("/tmp/saaio-{uid}"))
        );
        assert_eq!(earlier_socket(&deep()), Some(socket));
        assert_eq!(earlier_socket(&Store::at(PathBuf::from("/state"))), None);
    }

    #[test]
    fn refuses_to_start_beside_a_server_at_the_earlier_place() {
        let dir = private_dir();
        let earlier = dir.path().join("earlier.sock");

        refuse_earlier(&earlier).unwrap();
        let _listener = UnixListener::bind(&earlier).unwrap();
        let error = refuse_earlier(&earlier).unwrap_err().to_string();

        assert!(error.contains("earlier version"), "{error}");
        assert!(error.contains("saaio --stop"), "{error}");
    }

    #[test]
    fn keeps_the_socket_in_the_state_directory() {
        let store = Store::at(PathBuf::from("/state/saaio"));

        assert_eq!(
            socket_path(&store, &[PathBuf::from("/run/user/501")]),
            PathBuf::from("/state/saaio/server.sock")
        );
    }

    #[test]
    fn starts_the_server_without_the_identity_of_the_session_it_comes_from() {
        let command = server_command(
            Path::new("/bin/saaio"),
            &[("SAAIO_HOME".into(), "/state".into())],
        );
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                let value = value.map(|value| value.to_string_lossy().into_owned());
                (key.to_string_lossy().into_owned(), value)
            })
            .collect();

        for var in worktree::HOOK_VARS
            .iter()
            .chain(&[pane::MASTER_ENV, pane::PROOF_ENV])
        {
            assert!(
                envs.contains(&(var.to_string(), None)),
                "{var} removed: {envs:?}"
            );
        }
        assert!(envs.contains(&("SAAIO_HOME".into(), Some("/state".into()))));
    }
}
