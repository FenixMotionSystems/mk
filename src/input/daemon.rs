use super::Backend;
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// Socket of a daemon started as root (directly or under sudo).
const ROOT_SOCKET_PATH: &str = "/run/mk-daemon.sock";
/// Per-user runtime directory fallback when `XDG_RUNTIME_DIR` is unset.
const RUN_USER_DIR: &str = "/run/user";
/// Socket left behind by older versions in the world-writable /tmp. Only
/// checked to warn about an outdated daemon; never connected to.
const LEGACY_SOCKET_PATH: &str = "/tmp/mk-daemon.sock";
const SOCKET_FILE_NAME: &str = "mk-daemon.sock";

/// Socket path of a root daemon: `/run/mk-daemon.sock`.
pub fn socket_path_for_root() -> PathBuf {
    PathBuf::from(ROOT_SOCKET_PATH)
}

/// Socket path of a per-user daemon: `$XDG_RUNTIME_DIR/mk-daemon.sock`, or
/// `/run/user/<uid>/mk-daemon.sock` when `XDG_RUNTIME_DIR` is unset or empty.
///
/// Never /tmp: a world-writable directory lets anyone create the socket
/// before the daemon does and keep what the client sends.
pub fn socket_path_for_user(uid: u32, xdg_runtime_dir: Option<&str>) -> PathBuf {
    match xdg_runtime_dir {
        Some(dir) if !dir.is_empty() => Path::new(dir).join(SOCKET_FILE_NAME),
        _ => Path::new(RUN_USER_DIR)
            .join(uid.to_string())
            .join(SOCKET_FILE_NAME),
    }
}

fn xdg_runtime_dir() -> Option<String> {
    std::env::var("XDG_RUNTIME_DIR").ok()
}

/// Socket path this process should bind as a daemon: the root path when the
/// effective uid is 0 (root or sudo), the per-user path otherwise.
pub fn daemon_socket_path() -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        socket_path_for_root()
    } else {
        socket_path_for_user(uid, xdg_runtime_dir().as_deref())
    }
}

/// Socket paths a client tries, in order: its own user's daemon first, then
/// a root daemon.
pub fn client_socket_paths() -> Vec<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let mut paths = Vec::new();
    if uid != 0 {
        paths.push(socket_path_for_user(uid, xdg_runtime_dir().as_deref()));
    }
    let root = socket_path_for_root();
    if !paths.contains(&root) {
        paths.push(root);
    }
    paths
}

/// The socket an outdated daemon may still be listening on (`/tmp/...`).
pub fn legacy_socket_path() -> &'static Path {
    Path::new(LEGACY_SOCKET_PATH)
}

/// Clean up the old /tmp socket left by versions that bound there: a stale
/// socket nobody answers on is removed; one that still answers is an error for
/// the caller to report, not to stop on (whoever listens there may be anyone);
/// anything else at that path is left alone.
pub fn clean_legacy_socket() -> Result<()> {
    let path = legacy_socket_path();
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !meta.file_type().is_socket() {
        return Ok(());
    }
    if UnixStream::connect(path).is_ok() {
        bail!("an outdated mk-daemon is still running on {}", path.display());
    }
    std::fs::remove_file(path).with_context(|| format!("cannot remove old socket {}", path.display()))
}

/// Only root or the same user as us may be at the other end of the socket:
/// anyone else could be squatting the path.
pub fn peer_is_allowed(peer_uid: u32, my_uid: u32) -> bool {
    peer_uid == 0 || peer_uid == my_uid
}

/// Ask the kernel (SO_PEERCRED) who is at the other end of `stream` and
/// refuse to talk to anyone but root or the same user. Called before a
/// single byte of any command is written.
pub fn check_peer(stream: &UnixStream, my_uid: u32) -> Result<()> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        bail!(
            "could not verify who is behind the mk-daemon socket: {}",
            std::io::Error::last_os_error()
        );
    }
    if !peer_is_allowed(cred.uid, my_uid) {
        bail!(
            "refusing to talk to the mk-daemon socket: its owner is uid {}, \
             which is neither root nor you (uid {my_uid})",
            cred.uid
        );
    }
    Ok(())
}

/// Make `path` safe to bind: a stale socket left by a dead daemon is removed;
/// a live daemon, or anything that is not a socket, is an error and is left
/// untouched.
pub fn prepare_socket_path(path: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).context(format!("cannot inspect {}", path.display())),
    };
    if !meta.file_type().is_socket() {
        bail!(
            "refusing to replace {}: it exists and is not a socket",
            path.display()
        );
    }
    if UnixStream::connect(path).is_ok() {
        bail!("a mk-daemon is already running on {}", path.display());
    }
    std::fs::remove_file(path).context(format!("cannot remove stale socket {}", path.display()))
}

/// Bind a listener at `path` whose socket is born with mode 0600: the umask
/// is narrowed before bind, so there is no moment where it is group- or
/// world-accessible. The previous umask is restored afterwards.
pub fn bind_private_socket(path: &Path) -> Result<UnixListener> {
    let old_umask = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(old_umask) };
    bound.with_context(|| format!("failed to bind socket {}", path.display()))
}

/// Physical screen resolution, i.e. the pixel dimensions of what `mk
/// screenshot` captures — the space users read click coordinates from.
///
/// This matters under fractional display scaling. On Wayland, xcap's
/// `Monitor::width()/height()` report the LOGICAL size (e.g. 1728×1152 at
/// 1.667× scale), while xcap's *screenshots* are PHYSICAL pixels (2880×1920).
/// `scale_coords` maps a coordinate into the virtual absolute-pointer range
/// (0..32767) across this resolution; if it used the logical size, every
/// click would land off by the scale factor (≈1.667×) toward the bottom-right
/// — empirically confirmed on GNOME/Wayland (a click aimed at "File" opened
/// "Edit"). Recover the physical extent as `logical × scale_factor` so clicks
/// land where the screenshot shows. `scale_factor` is 1.0 when unscaled, so
/// this is a no-op on non-scaled displays.
///
/// NOTE: verified on Linux/Wayland (1.667× scale). The `× scale_factor`
/// recovery assumes `width()` is logical; validate on Windows/macOS before
/// relying on it there (see docs/computer-use-skill.md).
fn get_screen_resolution() -> (i32, i32) {
    if let Ok(monitors) = xcap::Monitor::all() {
        if let Some(m) = monitors.first() {
            if let (Ok(w), Ok(h)) = (m.width(), m.height()) {
                let scale = m.scale_factor().unwrap_or(1.0);
                let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                let pw = (w as f32 * scale).round() as i32;
                let ph = (h as f32 * scale).round() as i32;
                return (pw.max(1), ph.max(1));
            }
        }
    }
    (1920, 1080)
}

fn scale_coords(x: i32, y: i32) -> (i32, i32) {
    let (w, h) = get_screen_resolution();
    let scaled_x = (x as i64 * 32767 / w as i64) as i32;
    let scaled_y = (y as i64 * 32767 / h as i64) as i32;
    (scaled_x.clamp(0, 32767), scaled_y.clamp(0, 32767))
}

pub struct DaemonBackend;

impl Backend for DaemonBackend {
    fn type_text(&self, text: &str) -> Result<()> {
        if let Some(strokes) = super::layout::plan(text)? {
            for stroke in &strokes {
                self.press_key(stroke)?;
            }
            return Ok(());
        }
        let mut stream = connect()?;
        // Escape backslashes and newlines: the protocol uses \n as message
        // delimiter, so embedded newlines must be sent as the two-char sequence \n.
        let escaped: String = text.chars().flat_map(|c| match c {
            '\\' => vec!['\\', '\\'],
            '\n' => vec!['\\', 'n'],
            c => vec![c],
        }).collect();
        send_command(&mut stream, &format!("TYPE:{escaped}"))?;
        Ok(())
    }

    fn press_key(&self, key: &str) -> Result<()> {
        let mut stream = connect()?;
        send_command(&mut stream, &format!("KEY:{key}"))?;
        Ok(())
    }

    fn mouse_move(&self, x: i32, y: i32, duration_ms: u64) -> Result<()> {
        let (sx, sy) = scale_coords(x, y);
        let mut stream = connect()?;
        if duration_ms > 0 {
            send_command(&mut stream, &format!("MOVE_SMOOTH:{sx}:{sy}:{duration_ms}"))?;
        } else {
            send_command(&mut stream, &format!("MOVE:{sx}:{sy}"))?;
        }
        Ok(())
    }

    fn mouse_click(&self, x: i32, y: i32, button: &str, duration_ms: u64) -> Result<()> {
        self.mouse_move(x, y, duration_ms)?;
        let mut stream = connect()?;
        send_command(&mut stream, &format!("CLICK:{button}"))?;
        Ok(())
    }

    fn mouse_drag(&self, x1: i32, y1: i32, x2: i32, y2: i32, duration_ms: u64) -> Result<()> {
        self.mouse_move(x1, y1, 0)?;
        {
            let mut stream = connect()?;
            send_command(&mut stream, "MOUSE_DOWN:left")?;
        }
        self.mouse_move(x2, y2, duration_ms)?;
        {
            let mut stream = connect()?;
            send_command(&mut stream, "MOUSE_UP:left")?;
        }
        Ok(())
    }

    fn mouse_down(&self, button: &str) -> Result<()> {
        let mut stream = connect()?;
        send_command(&mut stream, &format!("MOUSE_DOWN:{button}"))?;
        Ok(())
    }

    fn mouse_up(&self, button: &str) -> Result<()> {
        let mut stream = connect()?;
        send_command(&mut stream, &format!("MOUSE_UP:{button}"))?;
        Ok(())
    }

    fn mouse_scroll(&self, clicks: i32, horizontal: bool) -> Result<()> {
        let mut stream = connect()?;
        send_command(&mut stream, &format!("SCROLL:{clicks}:{horizontal}"))?;
        Ok(())
    }

    fn display_name(&self) -> &str {
        "mk-daemon"
    }
}

fn connect() -> Result<UnixStream> {
    let uid = unsafe { libc::geteuid() };
    let paths = client_socket_paths();
    let mut last_error = None;
    for path in &paths {
        if !path.exists() {
            continue;
        }
        match UnixStream::connect(path) {
            Ok(stream) => {
                // A peer that is neither root nor us stops the search: we do
                // not talk to it and do not send it a single byte.
                check_peer(&stream, uid)?;
                return Ok(stream);
            }
            Err(e) => {
                last_error = Some(anyhow::Error::new(e).context(format!(
                    "Failed to connect to mk-daemon socket {}",
                    path.display()
                )));
            }
        }
    }
    if let Some(e) = last_error {
        return Err(e);
    }
    let looked: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    bail!(
        "mk-daemon is not running (no socket at {}).\n\
         Start it with: sudo mk-daemon\n\
         Or run: sudo mk daemon start",
        looked.join(" or ")
    );
}

fn send_command(stream: &mut UnixStream, cmd: &str) -> Result<String> {
    stream
        .write_all(format!("{cmd}\n").as_bytes())
        .context("Failed to send command to daemon")?;

    // The daemon keeps the connection open for further commands, so read a
    // single response line instead of reading to EOF (which would deadlock:
    // the client waiting for a close the daemon never sends).
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .context("Failed to read daemon response")?;

    let response = response.trim();
    if response.starts_with("ERR:") {
        bail!("Daemon error: {}", &response[4..]);
    }

    Ok(response.to_string())
}

/// Path of the live daemon socket this process would use, if any. The peer
/// behind it is verified (root or the same uid) before it counts as live.
pub fn active_socket_path() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    for path in client_socket_paths() {
        if !path.exists() {
            continue;
        }
        if let Ok(stream) = UnixStream::connect(&path)
            && check_peer(&stream, uid).is_ok()
        {
            return Some(path);
        }
    }
    None
}

pub fn daemon_is_running() -> bool {
    active_socket_path().is_some()
}

pub fn ping_daemon() -> Result<()> {
    let mut stream = connect()?;
    let response = send_command(&mut stream, "PING")?;
    if response == "OK" {
        Ok(())
    } else {
        bail!("Unexpected daemon response: {response}")
    }
}

/// Daemon protocol version (`VERSION` command, `OK:<n>`). Daemons older than
/// the VERSION command answer `ERR:unknown command`, which surfaces here as
/// an error — callers should report that as "legacy/unknown", not crash.
pub fn daemon_version() -> Result<String> {
    let mut stream = connect()?;
    let response = send_command(&mut stream, "VERSION")?;
    match response.strip_prefix("OK:") {
        Some(v) => Ok(v.to_string()),
        None => bail!("Unexpected daemon response: {response}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mk-daemon-test-{}-{tag}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // The mode test narrows the process umask while binding; make sure
        // this directory stays traversable either way.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn socket_paths_for_root_and_user() {
        assert_eq!(socket_path_for_root(), PathBuf::from("/run/mk-daemon.sock"));
        assert_eq!(
            socket_path_for_user(1000, Some("/run/user/1000")),
            PathBuf::from("/run/user/1000/mk-daemon.sock")
        );
        assert_eq!(
            socket_path_for_user(1000, None),
            PathBuf::from("/run/user/1000/mk-daemon.sock")
        );
        assert_eq!(
            socket_path_for_user(1000, Some("")),
            PathBuf::from("/run/user/1000/mk-daemon.sock")
        );
        assert!(!socket_path_for_user(1000, None)
            .to_string_lossy()
            .contains("/tmp"));
    }

    #[test]
    fn peer_is_allowed_only_for_root_or_the_same_uid() {
        assert!(peer_is_allowed(0, 1000));
        assert!(peer_is_allowed(1000, 1000));
        assert!(!peer_is_allowed(1001, 1000));
        assert!(peer_is_allowed(0, 0));
        assert!(!peer_is_allowed(1000, 0));
    }

    #[test]
    fn check_peer_accepts_our_own_uid_and_rejects_another() {
        let me = unsafe { libc::geteuid() };
        let (a, _b) = UnixStream::pair().unwrap();
        check_peer(&a, me).expect("same uid must be accepted");

        let other = if me == 0 { 1 } else { me + 1 };
        let err = check_peer(&a, other).expect_err("a foreign peer must be refused");
        assert!(err.to_string().contains("neither root nor you"), "{err}");
    }

    #[test]
    fn socket_is_born_with_mode_0600() {
        let dir = temp_dir("mode");
        let path = dir.join("mk-daemon.sock");
        let listener = bind_private_socket(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_removes_a_stale_socket() {
        let dir = temp_dir("stale");
        let path = dir.join("mk-daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        drop(listener);
        assert!(path.exists(), "a dropped listener leaves its socket behind");

        prepare_socket_path(&path).expect("a stale socket must be cleaned up");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_refuses_a_live_daemon() {
        let dir = temp_dir("live");
        let path = dir.join("mk-daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();

        let err = prepare_socket_path(&path).expect_err("a live daemon must not be replaced");
        assert!(err.to_string().contains("already running"), "{err}");
        assert!(path.exists());
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_refuses_anything_that_is_not_a_socket() {
        let dir = temp_dir("file");
        let path = dir.join("mk-daemon.sock");
        std::fs::write(&path, b"not a socket").unwrap();

        let err = prepare_socket_path(&path).expect_err("a regular file must not be deleted");
        assert!(err.to_string().contains("not a socket"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
