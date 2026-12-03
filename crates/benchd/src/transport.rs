//! Listeners: the Windows named pipe (ACL'd) and the Linux unix socket. Both hand each accepted stream to `server::serve_connection`.

use crate::daemon::Daemon;
use crate::limits;
use crate::server::serve_connection;
use std::io;
use std::sync::Arc;

// ====================================================================================================
// Windows named pipe
// ====================================================================================================

#[cfg(windows)]
pub use pipe::PipeListener;

#[cfg(windows)]
mod pipe {
    use super::*;
    use crate::acl::SecurityAttrs;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    pub const PIPE_PREFIX: &str = r"\\.\pipe\";

    /// The pipe name must live in the pipe namespace on this machine.
    pub fn valid_pipe_name(name: &str) -> bool {
        name.len() > PIPE_PREFIX.len() && name.starts_with(PIPE_PREFIX) && !name[PIPE_PREFIX.len()..].contains(['\\', '/']) && name.len() < 200
    }

    pub struct PipeListener {
        name: String,
        attrs: SecurityAttrs,
        next: NamedPipeServer,
    }

    impl PipeListener {
        /// Create the first pipe instance. `first_pipe_instance(true)` makes this fail if another process already owns the name
        /// (no pipe squatting), and remote clients are refused.
        pub fn bind(name: &str, sddl: &str) -> io::Result<PipeListener> {
            if !valid_pipe_name(name) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("pipe name must look like {PIPE_PREFIX}<name>, got {name:?}")));
            }
            let attrs = SecurityAttrs::from_sddl(sddl)?;
            // SAFETY: `attrs` holds a valid SECURITY_ATTRIBUTES for the lifetime of this call and of the listener.
            let first = unsafe { ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create_with_security_attributes_raw(name, attrs.as_ptr())? };
            Ok(PipeListener { name: name.to_string(), attrs, next: first })
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        /// Accept clients until shutdown.
        pub async fn serve(mut self, d: Arc<Daemon>) -> io::Result<()> {
            let mut shutdown = d.shutdown_signal();
            loop {
                let conn = tokio::select! {
                    r = self.next.connect() => r,
                    _ = shutdown.changed() => return Ok(()),
                };
                // Make the next instance before handing this one off, so the name is never without a listener.
                // SAFETY: as in `bind`; this instance is not the first.
                let fresh = unsafe { ServerOptions::new().reject_remote_clients(true).create_with_security_attributes_raw(&self.name, self.attrs.as_ptr())? };
                let connected = std::mem::replace(&mut self.next, fresh);
                if let Err(e) = conn {
                    // A client that connects and vanishes must not take the server down.
                    log_warn!("pipe connect failed ({e}); continuing");
                    continue;
                }
                if d.hub.count() >= limits::MAX_CLIENTS {
                    log_warn!("refusing a client: {} already connected", limits::MAX_CLIENTS);
                    drop(connected);
                    continue;
                }
                tokio::spawn(serve_connection(connected, d.clone()));
            }
        }
    }
}

// ====================================================================================================
// Linux unix socket (not built or tested on the Windows dev PC)
// ====================================================================================================

/// Create the socket (stale-socket cleanup, bind, 0660). Kept separate from `serve_unix` so the caller can
/// report LISTENING only once the socket really exists, the same order as the Windows pipe path.
#[cfg(unix)]
pub fn bind_unix(path: &std::path::Path) -> io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // A stale socket from a crashed run would make bind fail. Only remove it if it really is a socket.
    if let Ok(md) = std::fs::symlink_metadata(path) {
        use std::os::unix::fs::FileTypeExt;
        if md.file_type().is_socket() {
            std::fs::remove_file(path)?;
        } else {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists and is not a socket", path.display())));
        }
    }
    let listener = UnixListener::bind(path)?;
    // 0660: owner (root) and the socket's group. The systemd unit runs with Group=curvebench, so the group is curvebench.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    log_info!("listening on {}", path.display());
    Ok(listener)
}

#[cfg(unix)]
pub async fn serve_unix(d: Arc<Daemon>, listener: tokio::net::UnixListener) -> io::Result<()> {
    let mut shutdown = d.shutdown_signal();
    loop {
        let (stream, _addr) = tokio::select! {
            r = listener.accept() => r?,
            _ = shutdown.changed() => return Ok(()),
        };
        if d.hub.count() >= limits::MAX_CLIENTS {
            log_warn!("refusing a client: {} already connected", limits::MAX_CLIENTS);
            continue;
        }
        tokio::spawn(serve_connection(stream, d.clone()));
    }
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    use super::pipe::*;

    #[test]
    fn pipe_names() {
        assert!(valid_pipe_name(r"\\.\pipe\curve-bench"));
        assert!(valid_pipe_name(r"\\.\pipe\curve-bench-test-1234"));
        for bad in [r"\\.\pipe\", r"\\.\pipe\a\b", r"\\server\pipe\x", "curve-bench", r"\\.\pipe\a/b", ""] {
            assert!(!valid_pipe_name(bad), "{bad:?}");
        }
    }
}
