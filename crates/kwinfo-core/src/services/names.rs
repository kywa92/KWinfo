//! What services are called: unit names cleaned up for people, application ids from app
//! units, application names from `.desktop` files, and user names from `/etc/passwd`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::ServiceKind;
use crate::sysroot::SysRoot;

/// Where `.desktop` files live, below the root; a user's own come from their home too.
const DESKTOP_DIRS: [&str; 4] = [
    "usr/share/applications",
    "usr/local/share/applications",
    "var/lib/snapd/desktop/applications",
    "var/lib/flatpak/exports/share/applications",
];

/// Below a user's home directory.
const HOME_DESKTOP_DIRS: [&str; 2] = [
    ".local/share/applications",
    ".local/share/flatpak/exports/share/applications",
];

/// Undoes systemd's escaping of unit names (`google\x2dchrome` → `google-chrome`).
pub fn unescape(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && bytes.get(i + 1) == Some(&b'x')
            && let Some(byte) = name
                .get(i + 2..i + 4)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `2f3b0c2a-7f0d-4b65-8d0e-0a4b0f0c3d1e`
fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The application id in an app unit's name, after systemd's convention for desktop
/// environments: `app[-<launcher>]-<ApplicationID>-<RANDOM>.scope` or
/// `app[-<launcher>]-<ApplicationID>[@<RANDOM>].service`, with `-` in the id escaped as
/// `\x2d`. Snaps run as `snap.<snap>.<app>-<UUID>.scope`; their id is `<snap>_<app>`, the
/// name of their `.desktop` file. `None` for units that are not apps.
pub fn app_id(unit: &str) -> Option<String> {
    if let Some(rest) = unit
        .strip_prefix("snap.")
        .and_then(|r| r.strip_suffix(".scope"))
    {
        let stem = match rest.len().checked_sub(37) {
            Some(cut) if rest.as_bytes()[cut] == b'-' && is_uuid(&rest[cut + 1..]) => &rest[..cut],
            _ => rest,
        };
        let (snap, app) = stem.split_once('.')?;
        return Some(format!("{snap}_{app}"));
    }
    let rest = unit.strip_prefix("app-")?;
    let stem = if let Some(scope) = rest.strip_suffix(".scope") {
        match scope.rsplit_once('-') {
            Some((id, random))
                if !random.is_empty() && random.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                id
            }
            _ => scope,
        }
    } else {
        let service = rest.strip_suffix(".service")?;
        service.split_once('@').map_or(service, |(id, _)| id)
    };
    // With the id's own dashes escaped, a dash left over ends the launcher's name.
    let id = match stem.split_once('-') {
        Some((_launcher, id)) if !id.is_empty() => id,
        _ => stem,
    };
    (!id.is_empty()).then(|| unescape(id))
}

/// The name a user's unit is pinned by. D-Bus activated services carry the bus
/// connection (`dbus-:1.2-org.gnome.Shell.CalendarServer@0.service`), which changes with
/// every session; their key drops it.
pub fn user_unit_key(unit: &str) -> String {
    match dbus_service_name(unit) {
        Some(name) => format!("dbus-{name}"),
        None => unit.to_string(),
    }
}

/// `org.gnome.Shell.CalendarServer` from `dbus-:1.2-org.gnome.Shell.CalendarServer@0.service`.
fn dbus_service_name(unit: &str) -> Option<&str> {
    let rest = unit.strip_prefix("dbus-:")?.strip_suffix(".service")?;
    let (_connection, name) = rest.split_once('-')?;
    Some(name.split_once('@').map_or(name, |(name, _)| name))
}

/// Containers and virtual machines get one row each.
pub(crate) fn is_container(unit: &str) -> bool {
    [
        "docker-",
        "libpod-",
        "machine-",
        "lxc.payload.",
        "crio-",
        "cri-containerd-",
    ]
    .iter()
    .any(|prefix| unit.starts_with(prefix))
}

/// The view's name for a unit that is not an app.
pub fn unit_name(kind: ServiceKind, unit: &str) -> String {
    let stem = [".service", ".scope", ".socket", ".mount", ".swap"]
        .iter()
        .find_map(|suffix| unit.strip_suffix(suffix))
        .unwrap_or(unit);
    match kind {
        ServiceKind::Session => {
            let n = stem.strip_prefix("session-").unwrap_or(stem);
            format!("Login session {n}")
        }
        ServiceKind::Container => container_name(stem),
        ServiceKind::Other if unit == "init.scope" => "systemd".to_string(),
        ServiceKind::User if unit == "init.scope" => "systemd --user".to_string(),
        ServiceKind::User => match dbus_service_name(unit) {
            Some(name) => name.to_string(),
            None => unescape(stem),
        },
        _ => unescape(stem),
    }
}

/// "docker 0123456789ab", "podman 89abcdef0123", the machine's name, ...
fn container_name(stem: &str) -> String {
    let short = |id: &str| id.chars().take(12).collect::<String>();
    if let Some(id) = stem.strip_prefix("docker-") {
        format!("docker {}", short(id))
    } else if let Some(id) = stem.strip_prefix("libpod-") {
        format!("podman {}", short(id))
    } else if let Some(id) = stem
        .strip_prefix("crio-")
        .or_else(|| stem.strip_prefix("cri-containerd-"))
    {
        format!("container {}", short(id))
    } else if let Some(name) = stem.strip_prefix("machine-") {
        unescape(name)
    } else if let Some(name) = stem.strip_prefix("lxc.payload.") {
        name.to_string()
    } else {
        unescape(stem)
    }
}

/// An app's name when no `.desktop` file has one: `Nautilus` from `org.gnome.Nautilus`,
/// `firefox` from the snap id `firefox_firefox`.
pub fn fallback_app_name(id: &str) -> String {
    if let Some((_, app)) = id.split_once('_') {
        return app.to_string();
    }
    id.rsplit('.').next().unwrap_or(id).to_string()
}

/// The `Name=` of a `.desktop` file's `[Desktop Entry]` group.
pub(crate) fn desktop_entry_name(text: &str) -> Option<String> {
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry && let Some(name) = line.strip_prefix("Name=") {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// `/etc/passwd` as uid → (name, home).
pub(crate) fn parse_passwd(text: &str) -> HashMap<u32, (String, PathBuf)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            let uid = fields.get(2)?.parse().ok()?;
            Some((
                uid,
                (fields[0].to_string(), PathBuf::from(fields.get(5)?.trim())),
            ))
        })
        .collect()
}

/// Names services, keeping what it read from `.desktop` files and `/etc/passwd`.
pub(crate) struct Namer {
    root: SysRoot,
    users: HashMap<u32, (String, PathBuf)>,
    apps: HashMap<(u32, String), String>,
}

impl Namer {
    pub fn new(root: SysRoot) -> Self {
        let mut namer = Self {
            root,
            users: HashMap::new(),
            apps: HashMap::new(),
        };
        namer.refresh();
        namer
    }

    /// Reads `/etc/passwd` again and forgets the application names found so far.
    pub fn refresh(&mut self) {
        self.users = std::fs::read_to_string(self.root.path("etc/passwd"))
            .map(|text| parse_passwd(&text))
            .unwrap_or_default();
        self.apps.clear();
    }

    pub fn user(&self, uid: u32) -> Option<String> {
        self.users.get(&uid).map(|(name, _)| name.clone())
    }

    /// The application's name for `uid`, from its `.desktop` file: the user's own first,
    /// then the system's.
    pub fn app(&mut self, uid: u32, id: &str) -> String {
        if let Some(name) = self.apps.get(&(uid, id.to_string())) {
            return name.clone();
        }
        let file = format!("{id}.desktop");
        let home: Option<&Path> = self.users.get(&uid).map(|(_, home)| home.as_path());
        let home_dirs = home.into_iter().flat_map(|home| {
            let home = home.strip_prefix("/").unwrap_or(home).to_path_buf();
            HOME_DESKTOP_DIRS.iter().map(move |dir| home.join(dir))
        });
        let name = home_dirs
            .chain(DESKTOP_DIRS.iter().map(PathBuf::from))
            .find_map(|dir| {
                let text = std::fs::read_to_string(self.root.path(dir.join(&file))).ok()?;
                desktop_entry_name(&text)
            })
            .unwrap_or_else(|| fallback_app_name(id));
        self.apps.insert((uid, id.to_string()), name.clone());
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::test_support::x1carbon_root;

    #[test]
    fn app_ids_follow_the_systemd_convention() {
        assert_eq!(
            app_id("app-gnome-org.gnome.Nautilus-777.scope").as_deref(),
            Some("org.gnome.Nautilus")
        );
        assert_eq!(
            app_id(r"app-gnome-google\x2dchrome-2020.scope").as_deref(),
            Some("google-chrome")
        );
        assert_eq!(
            app_id("app-flatpak-org.gimp.GIMP-3030.scope").as_deref(),
            Some("org.gimp.GIMP")
        );
        assert_eq!(
            app_id("app-org.kde.konsole-a1b2c3d4e5.scope").as_deref(),
            Some("org.kde.konsole")
        );
        assert_eq!(
            app_id("app-gnome-org.gnome.Calculator@123456.service").as_deref(),
            Some("org.gnome.Calculator")
        );
        assert_eq!(
            app_id("snap.firefox.firefox-2f3b0c2a-7f0d-4b65-8d0e-0a4b0f0c3d1e.scope").as_deref(),
            Some("firefox_firefox")
        );
        assert_eq!(app_id("pipewire.service"), None);
        assert_eq!(app_id("session-2.scope"), None);
    }

    #[test]
    fn units_get_readable_names() {
        assert_eq!(unit_name(ServiceKind::System, "ssh.service"), "ssh");
        assert_eq!(unit_name(ServiceKind::Other, "init.scope"), "systemd");
        assert_eq!(unit_name(ServiceKind::User, "init.scope"), "systemd --user");
        assert_eq!(
            unit_name(ServiceKind::Session, "session-2.scope"),
            "Login session 2"
        );
        assert_eq!(
            unit_name(
                ServiceKind::Container,
                "docker-0123456789abcdef0123456789abcdef.scope"
            ),
            "docker 0123456789ab"
        );
        assert_eq!(
            unit_name(ServiceKind::Container, r"machine-qemu\x2d1\x2dwin11.scope"),
            "qemu-1-win11"
        );
        assert_eq!(
            unit_name(
                ServiceKind::User,
                "dbus-:1.2-org.gnome.Shell.CalendarServer@0.service"
            ),
            "org.gnome.Shell.CalendarServer"
        );
        assert_eq!(
            user_unit_key("dbus-:1.2-org.gnome.Shell.CalendarServer@0.service"),
            "dbus-org.gnome.Shell.CalendarServer"
        );
        assert_eq!(user_unit_key("pipewire.service"), "pipewire.service");
    }

    #[test]
    fn app_names_come_from_desktop_files() {
        let mut namer = Namer::new(x1carbon_root());
        assert_eq!(namer.user(1000).as_deref(), Some("sam"));
        assert_eq!(namer.app(1000, "org.gnome.Nautilus"), "Files");
        assert_eq!(namer.app(1000, "firefox_firefox"), "Firefox Web Browser");
        assert_eq!(
            namer.app(1000, "org.gimp.GIMP"),
            "GNU Image Manipulation Program"
        );
        assert_eq!(namer.app(1000, "google-chrome"), "Google Chrome");
        assert_eq!(namer.app(1000, "org.example.Missing"), "Missing");
        assert_eq!(fallback_app_name("code_code"), "code");
    }

    #[test]
    fn desktop_entries_skip_actions() {
        let text = "[Desktop Action new]\nName=New Window\n[Desktop Entry]\nName=Files\n";
        assert_eq!(desktop_entry_name(text).as_deref(), Some("Files"));
        assert_eq!(desktop_entry_name("[Desktop Entry]\nExec=x\n"), None);
    }
}
