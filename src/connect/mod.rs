//! Host-specific DeskDive MCP registration.
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table};

mod jsonc;

/// Several clients can use the desktop through the resident daemon on a Mac.
/// It also holds the screen permissions, so each client need not ask again.
const SERVER_ARGS: &[&str] = if cfg!(target_os = "macos") {
    &["mcp", "--shared"]
} else {
    &["mcp"]
};
/// Every argument list that DeskDive has ever registered.
const KNOWN_ARGS: [&[&str]; 2] = [&["mcp"], &["mcp", "--shared"]];

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HostKind {
    #[value(alias = "claude")]
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    #[value(name = "opencode", alias = "open-code")]
    OpenCode,
    Cursor,
    #[value(alias = "agy")]
    Antigravity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectOutcome {
    Added,
    /// An entry from an older DeskDive now has the current arguments.
    Updated,
    AlreadyConnected,
    Removed,
    AlreadyDisconnected,
}

impl HostKind {
    pub fn default_path(self) -> io::Result<PathBuf> {
        let home =
            std::env::home_dir().ok_or_else(|| io::Error::other("home directory unavailable"))?;
        if self == Self::OpenCode {
            let commented = home.join(".config/opencode/opencode.jsonc");
            if commented.exists() {
                return Ok(commented);
            }
        }
        Ok(home.join(match self {
            Self::ClaudeCode => ".claude.json",
            Self::ClaudeDesktop if cfg!(target_os = "macos") => {
                "Library/Application Support/Claude/claude_desktop_config.json"
            }
            Self::ClaudeDesktop if cfg!(windows) => {
                "AppData/Roaming/Claude/claude_desktop_config.json"
            }
            Self::ClaudeDesktop => ".config/Claude/claude_desktop_config.json",
            Self::Codex => ".codex/config.toml",
            Self::OpenCode => ".config/opencode/opencode.json",
            Self::Cursor => ".cursor/mcp.json",
            Self::Antigravity => ".gemini/config/mcp_config.json",
        }))
    }

    /// Where a JSON configuration keeps the entry. Codex uses TOML.
    fn json_path(self) -> &'static [&'static str] {
        match self {
            Self::OpenCode => &["mcp", "servers", "deskdive"],
            _ => &["mcpServers", "deskdive"],
        }
    }

    fn json_entry(self, command: &str, args: &[&str]) -> Value {
        match self {
            Self::OpenCode => {
                let command: Vec<_> = [command].iter().chain(args).copied().collect();
                json!({"type":"local","command":command})
            }
            _ => json!({"command":command,"args":args}),
        }
    }

    /// The configuration to paste for a server started with this command.
    pub fn snippet(self, command: &str, args: &[&str]) -> io::Result<String> {
        if self == Self::Codex {
            return Ok(edit_toml("", Some((command, args)))?.0.unwrap_or_default());
        }
        let nested = self.json_path().iter().rev().fold(
            self.json_entry(command, args),
            |value, key| json!({*key: value}),
        );
        Ok(serde_json::to_string_pretty(&nested)? + "\n")
    }
}
pub fn connect(
    host: HostKind,
    binary_path: &Path,
    config_path_override: Option<&Path>,
) -> io::Result<ConnectOutcome> {
    update(
        host,
        Some(binary_path.to_str().ok_or(io::ErrorKind::InvalidInput)?),
        config_path_override,
    )
}
pub fn disconnect(
    host: HostKind,
    config_path_override: Option<&Path>,
) -> io::Result<ConnectOutcome> {
    update(host, None, config_path_override)
}
fn update(host: HostKind, binary: Option<&str>, path: Option<&Path>) -> io::Result<ConnectOutcome> {
    let given = match path {
        Some(p) => p.to_owned(),
        None => host.default_path()?,
    };
    // Dotfiles are often symlinks. Replace the file, not the link.
    let path = if given.is_symlink() {
        fs::canonicalize(&given)?
    } else {
        given.clone()
    };
    let server = binary.map(|command| (command, SERVER_ARGS));
    // Claude Code rewrites its file while it runs. Never undo what it wrote.
    for _ in 0..5 {
        let original = read(&path)?;
        let raw = original.as_deref().unwrap_or_default();
        let (next, outcome) = match host {
            HostKind::Codex => edit_toml(raw, server),
            _ => edit_json(host, raw, server),
        }
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let Some(next) = next else {
            return Ok(outcome);
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let permissions = match &original {
            Some(original) => {
                replace(&backup_path(&given), original, None, || Ok(true))?;
                Some(fs::metadata(&path)?.permissions())
            }
            None => None,
        };
        if replace(&path, &next, permissions, || Ok(read(&path)? == original))? {
            return Ok(outcome);
        }
    }
    Err(io::Error::other(
        "another program keeps changing the configuration; quit it and try again",
    ))
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(".deskdive.bak");
    path.with_file_name(name)
}

/// Swap in the whole file at once, if `still_valid` agrees at the last moment.
/// These files can hold keys, so a new one is private.
fn replace(
    path: &Path,
    text: &str,
    permissions: Option<fs::Permissions>,
    still_valid: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        if let Some(permissions) = permissions {
            f.set_permissions(permissions)?;
        }
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        if !still_valid()? {
            return Ok(false);
        }
        fs::rename(&tmp, path)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn our_executable(command: &str) -> bool {
    // Only the absolute command emitted by this installation is ours. A
    // wrapper can share both its basename and its arguments with DeskDive.
    let path = Path::new(command);
    path.is_absolute() && std::env::current_exe().is_ok_and(|exe| exe == path)
}

fn known_args(args: &[&str]) -> bool {
    KNOWN_ARGS.contains(&args)
}

fn is_managed_json(host: HostKind, entry: &Value) -> bool {
    let words = |value: &Value| -> Option<Vec<String>> {
        value
            .as_array()?
            .iter()
            .map(|word| word.as_str().map(str::to_owned))
            .collect()
    };
    let parts = match host {
        HostKind::OpenCode => words(&entry["command"]),
        _ => entry["command"]
            .as_str()
            .zip(words(&entry["args"]))
            .map(|(command, args)| [vec![command.to_owned()], args].concat()),
    };
    let Some(parts) = parts else { return false };
    let parts: Vec<_> = parts.iter().map(String::as_str).collect();
    let [command, args @ ..] = parts.as_slice() else {
        return false;
    };
    // Any other key, such as env, is the person's own.
    our_executable(command) && known_args(args) && *entry == host.json_entry(command, args)
}

fn is_managed_toml(item: &Item) -> bool {
    item.as_table_like().is_some_and(|t| {
        t.len() == 2
            && t.get("command")
                .and_then(Item::as_str)
                .is_some_and(our_executable)
            && t.get("args")
                .and_then(Item::as_array)
                .and_then(|args| {
                    args.iter()
                        .map(|arg| arg.as_str())
                        .collect::<Option<Vec<_>>>()
                })
                .is_some_and(|args| known_args(&args))
    })
}

type Server<'a> = (&'a str, &'a [&'a str]);
/// The new text, or None when nothing has to change.
type Edited = (Option<String>, ConnectOutcome);

fn edit_json(host: HostKind, raw: &str, server: Option<Server>) -> io::Result<Edited> {
    use ConnectOutcome::*;
    let raw = if raw.trim().is_empty() { "{}\n" } else { raw };
    let root = jsonc::parse(raw)?;
    if !root.is_object() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = host.json_path();
    let current = path.iter().try_fold(&root, |value, key| value.get(key));
    let ours = current.is_some_and(|entry| is_managed_json(host, entry));
    Ok(match server {
        Some((command, args)) => {
            let entry = host.json_entry(command, args);
            match current {
                None => (Some(jsonc::set(raw, path, &entry)?), Added),
                Some(old) if ours && *old != entry => {
                    (Some(jsonc::set(raw, path, &entry)?), Updated)
                }
                Some(_) => (None, AlreadyConnected),
            }
        }
        None if ours => (Some(jsonc::remove(raw, path)?), Removed),
        None => (None, AlreadyDisconnected),
    })
}

fn edit_toml(raw: &str, server: Option<Server>) -> io::Result<Edited> {
    use ConnectOutcome::*;
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let outcome = if let Some((command, args)) = server {
        let args = toml_edit::value(args.iter().copied().collect::<toml_edit::Array>());
        let servers = doc
            .entry("mcp_servers")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or(io::ErrorKind::InvalidData)?;
        if let Some(entry) = servers.get_mut("deskdive") {
            let current = entry.get("args").map(|args| args.to_string());
            if !is_managed_toml(entry) || current.is_some_and(|old| old.trim() == args.to_string())
            {
                return Ok((None, AlreadyConnected));
            }
            entry["args"] = args;
            Updated
        } else {
            let mut entry = Table::new();
            entry["command"] = toml_edit::value(command);
            entry["args"] = args;
            servers.insert("deskdive", Item::Table(entry));
            Added
        }
    } else {
        let Some(servers) = doc
            .get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .filter(|servers| servers.get("deskdive").is_some_and(is_managed_toml))
        else {
            return Ok((None, AlreadyDisconnected));
        };
        servers.remove("deskdive");
        if servers.is_empty() {
            doc.remove("mcp_servers");
        }
        Removed
    };
    Ok((Some(doc.to_string()), outcome))
}
