//! Which units get a row: a walk of the cgroup v2 hierarchy (PLAN.md section 3.8).
//!
//! Every `.service`, `.scope`, `.socket`, `.mount` and `.swap` cgroup is a row. The walk
//! goes down through slices and into `user@UID.service`, so a user's services and apps
//! are rows of their own, and into no other unit: a service that delegates its cgroup
//! (a container runtime) or a container's scope is one row with everything below it.
//! cgroup v2 accounting is hierarchical, so that row's figures include it all.

use std::path::Path;
use std::sync::Arc;

use super::ServiceKind;
use super::names::{app_id, is_container, user_unit_key};
use crate::sysroot::{SysRoot, list_dir, read_string};

/// A cgroup that gets a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitCgroup {
    /// Below the cgroup root, without a leading slash: `system.slice/nginx.service`.
    pub path: String,
    /// The unit, as systemd names it (escaped): the last part of `path`.
    pub unit: String,
    /// The row's service key; several apps' scopes share one.
    pub key: Arc<str>,
    pub kind: ServiceKind,
    /// The owner, for a user's units.
    pub uid: Option<u32>,
    /// For an app, its application id.
    pub app: Option<String>,
}

#[derive(Clone, Copy)]
enum Context {
    /// The system manager's tree.
    System,
    /// `user-UID.slice`, outside the user's manager: login sessions.
    UserSlice(u32),
    /// Inside `user@UID.service`, the user's own manager.
    UserManager(u32),
}

const UNIT_SUFFIXES: [&str; 5] = [".service", ".scope", ".socket", ".mount", ".swap"];

/// Every cgroup that gets a row, or `None` without a cgroup v2 hierarchy.
pub fn list(root: &SysRoot) -> Option<Vec<UnitCgroup>> {
    let base = root.sys("fs/cgroup");
    if !base.join("cgroup.controllers").is_file() {
        return None;
    }
    let mut out = Vec::new();
    walk(&base, "", Context::System, &mut out);
    Some(out)
}

/// `1000` from `user-1000.slice`.
fn user_slice_uid(name: &str) -> Option<u32> {
    name.strip_prefix("user-")?
        .strip_suffix(".slice")?
        .parse()
        .ok()
}

/// `1000` from `user@1000.service`.
fn user_manager_uid(name: &str) -> Option<u32> {
    name.strip_prefix("user@")?
        .strip_suffix(".service")?
        .parse()
        .ok()
}

fn walk(dir: &Path, rel: &str, context: Context, out: &mut Vec<UnitCgroup>) {
    for name in list_dir(dir) {
        let path = dir.join(&name);
        if !path.is_dir() {
            continue;
        }
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if name.ends_with(".slice") {
            let context = match (context, user_slice_uid(&name)) {
                (Context::System, Some(uid)) => Context::UserSlice(uid),
                (context, _) => context,
            };
            walk(&path, &child, context, out);
        } else if let (Context::System | Context::UserSlice(_), Some(uid)) =
            (context, user_manager_uid(&name))
        {
            walk(&path, &child, Context::UserManager(uid), out);
        } else if UNIT_SUFFIXES.iter().any(|s| name.ends_with(s)) || is_container(&name) {
            out.push(classify(&name, child, context));
        }
    }
}

fn classify(name: &str, path: String, context: Context) -> UnitCgroup {
    let (kind, key, uid, app) = match context {
        Context::System => {
            let kind = if is_container(name) {
                ServiceKind::Container
            } else if name.ends_with(".service") {
                ServiceKind::System
            } else {
                ServiceKind::Other
            };
            (kind, format!("{}:{name}", kind.key_prefix()), None, None)
        }
        Context::UserSlice(uid) => {
            let kind = if name.starts_with("session-") {
                ServiceKind::Session
            } else {
                ServiceKind::User
            };
            (
                kind,
                format!("{}:{uid}:{name}", kind.key_prefix()),
                Some(uid),
                None,
            )
        }
        Context::UserManager(uid) => match app_id(name) {
            Some(id) => (
                ServiceKind::App,
                format!("app:{uid}:{id}"),
                Some(uid),
                Some(id),
            ),
            None => (
                ServiceKind::User,
                format!("user:{uid}:{}", user_unit_key(name)),
                Some(uid),
                None,
            ),
        },
    };
    UnitCgroup {
        path,
        unit: name.to_string(),
        key: Arc::from(key.as_str()),
        kind,
        uid,
        app,
    }
}

/// What a key says about its service: kind, owner, and the unit or application id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedKey<'a> {
    pub kind: ServiceKind,
    pub uid: Option<u32>,
    /// The unit, or for an app its id.
    pub name: &'a str,
}

/// Splits a service key; `None` for something that is not one.
pub fn parse_key(key: &str) -> Option<ParsedKey<'_>> {
    let (prefix, rest) = key.split_once(':')?;
    let kind = ServiceKind::from_key_prefix(prefix)?;
    let (uid, name) = match kind {
        ServiceKind::System | ServiceKind::Container | ServiceKind::Other => (None, rest),
        _ => {
            let (uid, name) = rest.split_once(':')?;
            (Some(uid.parse().ok()?), name)
        }
    };
    (!name.is_empty()).then_some(ParsedKey { kind, uid, name })
}

/// `usage_usec` from a cgroup's `cpu.stat`, which exists whether or not the cpu
/// controller is enabled.
pub(crate) fn cpu_usage_usec(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .and_then(|v| v.trim().parse().ok())
}

/// A process's cgroup v2 path from `/proc/<pid>/cgroup`, without the leading slash.
pub(crate) fn process_cgroup(root: &SysRoot, pid: u32) -> Option<String> {
    let text = std::fs::read_to_string(root.proc(format!("{pid}/cgroup"))).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|path| path.trim().trim_start_matches('/').to_string())
}

/// `memory.current`, absent without memory accounting.
pub(crate) fn memory_current(root: &SysRoot, path: &str) -> Option<u64> {
    read_string(&root.sys("fs/cgroup").join(path).join("memory.current"))?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::x1carbon_root;

    #[test]
    fn walks_into_slices_and_user_managers_only() {
        let units = list(&x1carbon_root()).expect("cgroup v2");
        let keys: Vec<(&str, ServiceKind)> = units.iter().map(|u| (&*u.key, u.kind)).collect();
        assert_eq!(
            keys,
            [
                ("other:init.scope", ServiceKind::Other),
                ("system:NetworkManager.service", ServiceKind::System),
                ("system:cups.service", ServiceKind::System),
                (
                    "container:docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope",
                    ServiceKind::Container
                ),
                ("system:jellyfin.service", ServiceKind::System),
                ("system:ssh.service", ServiceKind::System),
                ("system:systemd-journald.service", ServiceKind::System),
                ("session:1000:session-2.scope", ServiceKind::Session),
                ("app:1000:org.gimp.GIMP", ServiceKind::App),
                ("app:1000:google-chrome", ServiceKind::App),
                ("app:1000:org.gnome.Nautilus", ServiceKind::App),
                (
                    "user:1000:dbus-org.gnome.Shell.CalendarServer",
                    ServiceKind::User
                ),
                ("user:1000:pipewire.service", ServiceKind::User),
                ("app:1000:firefox_firefox", ServiceKind::App),
                ("app:1000:firefox_firefox", ServiceKind::App),
                ("user:1000:init.scope", ServiceKind::User),
                (
                    "user:1000:org.gnome.Shell@wayland.service",
                    ServiceKind::User
                ),
                ("app:1001:org.gnome.Nautilus", ServiceKind::App),
                ("user:1001:init.scope", ServiceKind::User),
            ]
        );
        let shell = units
            .iter()
            .find(|u| u.unit == "org.gnome.Shell@wayland.service")
            .unwrap();
        assert_eq!(
            shell.path,
            "user.slice/user-1000.slice/user@1000.service/session.slice/org.gnome.Shell@wayland.service"
        );
        assert_eq!(shell.uid, Some(1000));
    }

    #[test]
    fn no_cgroup_v2_no_units() {
        assert_eq!(list(&crate::backends::test_support::fixture_root()), None);
    }

    #[test]
    fn keys_round_trip() {
        assert_eq!(
            parse_key("app:1000:org.gnome.Nautilus"),
            Some(ParsedKey {
                kind: ServiceKind::App,
                uid: Some(1000),
                name: "org.gnome.Nautilus"
            })
        );
        assert_eq!(
            parse_key("system:nginx.service"),
            Some(ParsedKey {
                kind: ServiceKind::System,
                uid: None,
                name: "nginx.service"
            })
        );
        assert_eq!(parse_key("user:x:pipewire.service"), None);
        assert_eq!(parse_key("cpu:0"), None);
        assert_eq!(parse_key("system:"), None);
    }

    #[test]
    fn cpu_stat_and_process_cgroups() {
        assert_eq!(
            cpu_usage_usec("usage_usec 4200000\nuser_usec 3150000\n"),
            Some(4_200_000)
        );
        assert_eq!(cpu_usage_usec("nr_periods 0\n"), None);
        assert_eq!(
            process_cgroup(&x1carbon_root(), 900).as_deref(),
            Some("system.slice/jellyfin.service")
        );
        assert_eq!(
            memory_current(&x1carbon_root(), "system.slice/ssh.service"),
            Some(6_291_456)
        );
        assert_eq!(
            memory_current(&x1carbon_root(), "system.slice/cups.service"),
            None
        );
    }
}
