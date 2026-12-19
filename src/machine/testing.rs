//! A stand-in for ssh, so tests can treat this machine as another one.

use std::path::{Path, PathBuf};

use super::Machine;

/// The shim: skips ssh's options and the destination, then joins what is
/// left with spaces, as ssh does, and runs it with `sh -c` here, as the
/// machine's login shell would: a quoting mistake shows as it would over
/// ssh. It serves as git's ssh too (`<ssh> [options] host "git-upload-pack
/// '/path'"`). A destination starting with `offline`, `denied` or
/// `changed` fails as ssh does when a machine is unreachable, refuses the
/// key, or shows another host key; user `refused` is turned away as
/// Tailscale SSH turns away a user its policy does not allow; one starting with `chatty` prints a
/// greeting first, as a `~/.bashrc` may; one starting with `slow` takes a
/// second to answer. One starting with `unknown` shows a host key never
/// seen: refused, unless a known-hosts file of the caller's own is given
/// (`UserKnownHostsFile`), which gets the key.
const SHIM: &str = r#"#!/bin/sh
khf=
while [ $# -gt 0 ]; do
  case $1 in
    --) shift; break ;;
    -o)
      case $2 in UserKnownHostsFile=*) khf=${2#UserKnownHostsFile=}; khf=${khf#\"}; khf=${khf%\"} ;; esac
      shift 2 ;;
    -[BbcDEeFIiJLlmOoPpQRSWw]) shift 2 ;;
    -*) shift ;;
    *) break ;;
  esac
done
dest=$1
shift
case $dest in
  offline*) echo "ssh: connect to host $dest port 22: Connection refused" >&2; exit 255 ;;
  denied*) echo "$dest: Permission denied (publickey,password)." >&2; exit 255 ;;
  refused@*)
    echo 'tailscale: tailnet policy does not permit you to SSH as user "refused"' >&2
    echo 'Connection closed by 100.64.0.2 port 22' >&2
    exit 255 ;;
  changed*)
    echo '@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@' >&2
    echo '@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @' >&2
    echo 'Host key verification failed.' >&2
    exit 255 ;;
  unknown*)
    if [ -n "$khf" ]; then
      echo "$dest ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIImbt1dspdkHMVZqJ3fojkCm3PHyvsQQON39nWm72u/K" >> "$khf"
      exit 0
    fi
    echo "No ED25519 host key is known for $dest and you have requested strict checking." >&2
    echo 'Host key verification failed.' >&2
    exit 255 ;;
  chatty*) echo 'Welcome! You have new mail.' ;;
  slow*) sleep 1 ;;
esac
exec sh -c "$*"
"#;

/// Writes the shim (once per test run) and makes every ssh call of this
/// run use it.
pub(crate) fn install_shim() -> PathBuf {
    super::ssh::TEST_PROGRAM
        .get_or_init(|| {
            let dir = Path::new(env!("OUT_DIR")).join("ssh-shim");
            std::fs::create_dir_all(&dir).unwrap();
            // Written beside, then moved into place: another test binary
            // may be running it.
            let path = dir.join("ssh");
            let written = dir.join(format!("ssh.{}", std::process::id()));
            std::fs::write(&written, SHIM).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::rename(&written, &path).unwrap();
            path
        })
        .clone()
}

/// A machine reached through the shim (this machine), connected: its
/// system and git learned. `roots` are where it looks for repositories.
pub(crate) fn machine(roots: &[&Path]) -> Machine {
    install_shim();
    let mut machine = Machine::new("Shim", "shim-host", &[]);
    let probe = super::remote::connect(&machine).unwrap();
    machine.learn(&probe);
    machine.roots = roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect();
    machine
}
