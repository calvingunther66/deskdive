//! Terminal command contracts. The current executable remains in `main.rs`.

use crate::{
    config::{AppConfig, HudAnchor, HudStyle, MemoryStore, SkinId},
    connect::{self, ConnectOutcome, HostKind},
    daemon::{DaemonIpc, DaemonStatus, IpcRequest, IpcResponse, JobRef},
    desktop::DesktopBackend,
    diagnostics::{self, HudSelfCheck},
    i18n::{I18nCatalog, Locale, MsgKey},
    overlay::{self, Overlay, OverlayError},
    telemetry::{HistoryRecord, JsonlLedger, UsageSummary},
    tui,
};
use clap::{Parser, Subcommand};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};
fn parse_locale(s: &str) -> Result<Locale, &'static str> {
    Locale::from_tag(s).ok_or("unsupported locale")
}
fn parse_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, String> {
    serde_json::from_value(s.into()).map_err(|e| e.to_string())
}
macro_rules! examples {
    ($($command:literal),+ $(,)?) => {
        concat!("EXAMPLES", $("\n  deskdive ", $command,)+ "\n\nDocumentation  ", env!("CARGO_PKG_HOMEPAGE"))
    };
}

#[derive(Parser)]
#[command(name="deskdive", version, color=clap::ColorChoice::Never, about = "Control your desktop with text or voice.",
    after_help = examples!("connect claude-code", "daemon status", "doctor"))]
pub struct Cli {
    #[arg(long, global = true)]
    /// Emit one machine-readable JSON result.
    pub json: bool,
    /// Language for text, such as en, de or zh-CN. Defaults to the system language.
    #[arg(long, global = true, value_name = "TAG", help_heading = "Display", value_parser = parse_locale)]
    pub locale: Option<Locale>,
    /// HUD position: top, middle or bottom, then left or right, such as top-right.
    #[arg(long, global = true, value_name = "PLACE", help_heading = "Display", value_parser = parse_enum::<HudAnchor>)]
    pub hud_anchor: Option<HudAnchor>,
    /// HUD style: pill, companion or tray-only.
    #[arg(long, global = true, value_name = "STYLE", help_heading = "Display", value_parser = parse_enum::<HudStyle>)]
    pub hud_style: Option<HudStyle>,
    /// Companion skin, by the name of its folder.
    #[arg(long, global = true, value_name = "NAME", help_heading = "Display")]
    pub skin: Option<SkinId>,
    /// Load model routes and profiles from a TOML file.
    #[arg(long, global = true, value_name = "TOML")]
    pub config: Option<PathBuf>,

    /// Distance in pixels from the top of the display to the HUD pill.
    /// Raise it on notched displays so the pill clears the camera housing
    /// (for example 72 on a 2x MacBook Pro). Clamped inside the display.
    #[arg(long, global = true, value_name = "PX", help_heading = "Display", default_value_t = overlay::DEFAULT_TOP_OFFSET)]
    pub hud_top_offset: u32,

    /// Override automatic HUD scaling (0.5 to 3.0).
    #[arg(long, global = true, value_name = "FACTOR", help_heading = "Display", value_parser = hud_scale)]
    pub hud_scale: Option<f32>,

    /// Display server to use. Normally detected automatically.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "wayland|x11")]
    pub session: Option<crate::session::Session>,

    /// Forget a display server choice saved at the prompt, then continue.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true)]
    pub forget_session: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Inspect or explicitly migrate the settings file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Manage named inference providers and role assignments.
    #[command(subcommand)]
    Provider(ProviderCommand),
    /// Manage the private credentials file.
    #[command(subcommand)]
    Credential(CredentialCommand),
    /// Open the terminal console.
    Ui,
    #[command(subcommand)]
    /// Manage the resident daemon.
    Daemon(DaemonCommand),
    /// Manage persistent profile memory.
    Memory {
        #[command(subcommand)]
        action: Option<MemoryCommand>,
    },
    #[command(subcommand)]
    /// Inspect or control the active session.
    Session(SessionCommand),
    #[command(about = I18nCatalog::detect().text(MsgKey::RecRow),
        after_help = examples!("record start", "record status --json", "record stop"))]
    Record {
        #[command(subcommand)]
        action: RecordCommand,
    },
    /// List agents, submit prompts and manage running jobs.
    Uplink {
        #[command(subcommand)]
        action: Option<UplinkCommand>,
    },
    /// Let Claude or another agent use DeskDive.
    Connect {
        /// Agent to register DeskDive with.
        host: HostKind,
        /// Settings file of the agent, if it is not in the usual place.
        #[arg(long, value_name = "FILE")]
        host_config: Option<PathBuf>,
    },
    /// Remove DeskDive from an agent.
    Disconnect {
        /// Agent to remove DeskDive from.
        host: HostKind,
        /// Settings file of the agent, if it is not in the usual place.
        #[arg(long, value_name = "FILE")]
        host_config: Option<PathBuf>,
    },
    /// Summarize token usage and cost.
    Usage {
        /// Days to include, counted in UTC. 1 is today.
        #[arg(long, value_name = "N", default_value_t = 1)]
        days: usize,
    },
    /// List recorded sessions.
    History {
        /// Days to include, counted in UTC. 1 is today.
        #[arg(long, value_name = "N", default_value_t = 1)]
        days: usize,
    },
    /// Check capture, HUD and input monitoring locally.
    SelfCheck,
    /// Start an interactive session. Type quit or press Escape twice to stop.
    ///
    /// With no configuration file, voice uses Gemini Live when available.
    /// Typed sessions prefer DeepSeek. Set GEMINI_API_KEY or DEEPSEEK_API_KEY
    /// in your environment or ~/.config/deskdive/env. The selected model
    /// receives your commands and screen captures when a display is connected.
    #[command(after_help = examples!("run", "run --text-only --prompt \"Describe the active window.\""))]
    Run {
        /// Start with this command.
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
        /// Disable microphone input and audio playback.
        #[arg(long)]
        text_only: bool,
        /// Trace redacted model events to stderr in a standalone session.
        #[arg(long, conflicts_with = "json")]
        dev: bool,
        /// Hide the HUD. With no display, only conversation is available.
        #[arg(long)]
        headless: bool,
    },
    /// Check the desktop, audio tools, local workers and model configuration.
    #[command(after_help = examples!("doctor --all-routes", "doctor --json | jq .", "doctor --config deskdive.example.toml"))]
    Doctor {
        /// Request an authenticated realtime handshake instead of the public probe.
        #[arg(long)]
        auth: bool,
        /// Check inactive providers, audio tools, and local GPU workers in addition to active routes.
        #[arg(long)]
        all_routes: bool,
    },
    /// Measure capture and selected models. Writes JSONL, JSON and CSV reports.
    #[command(after_help = examples!("bench --output runs/local", "bench --output runs/local --json | jq ."))]
    Bench {
        /// Directory for the benchmark reports.
        #[arg(long, value_name = "DIR")]
        output: PathBuf,
        /// Include OS-GUI-20. This moves the pointer and draws on the desktop.
        #[arg(long)]
        gui: bool,
    },
    /// Transcribe the microphone on this Mac, one line per thing said to the agent.
    ///
    /// Say the wake phrase, then talk. Speech outside a conversation is dropped.
    /// Audio is never stored or sent anywhere. Needs macOS 26 or later.
    #[cfg(target_os = "macos")]
    #[command(after_help = examples!("listen", "listen --wake \"computer\" --window 120", "listen --everything --json"))]
    Listen {
        /// Phrase that starts a conversation.
        #[arg(long, value_name = "PHRASE", default_value = "hey claude")]
        wake: String,
        /// Print all speech, including other people and speakers.
        #[arg(long, conflicts_with = "wake")]
        everything: bool,
        /// Seconds a conversation stays open after the last thing said.
        #[arg(long, value_name = "SECONDS", default_value_t = 60)]
        window: u64,
        /// Part of the name of the input to use, such as "macbook". Defaults to the system input.
        #[arg(long, value_name = "NAME")]
        microphone: Option<String>,
        /// Spoken language, such as en-US. Defaults to the system language.
        #[arg(long, value_name = "TAG")]
        language: Option<String>,
        /// Do not show what you say on screen. The panel needs DeskDive.app.
        #[arg(long)]
        no_panel: bool,
        /// Print live events for DeskDive.app.
        #[arg(long, hide = true, conflicts_with_all = ["wake", "everything"])]
        feed: bool,
    },
    /// Serve desktop tools over line-delimited JSON-RPC on standard I/O.
    #[command(after_help = examples!("mcp --print-config --host codex", "mcp --shared", "mcp --headless"))]
    Mcp {
        /// Print a stdio server configuration and exit.
        #[arg(long)]
        print_config: bool,
        /// Client to print the configuration for. Defaults to OpenCode.
        #[arg(long, value_enum, value_name = "HOST", requires = "print_config")]
        host: Option<HostKind>,
        /// Hide the HUD while keeping desktop tools available on a connected display.
        #[arg(long)]
        headless: bool,
        /// Join the resident daemon, starting it if needed, so several clients can connect at once. It keeps running after they exit.
        #[arg(long, conflicts_with = "headless")]
        shared: bool,
    },
    /// Register this executable's KDE desktop entry for KWin Wayland permissions.
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    #[command(after_help = examples!("register", "register --overwrite"))]
    Register {
        /// Update an existing deskdive.desktop entry instead of refusing.
        #[arg(long)]
        overwrite: bool,
    },
}

fn hud_scale(value: &str) -> Result<f32, &'static str> {
    value
        .parse::<f32>()
        .ok()
        .filter(|v| (0.5..=3.0).contains(v))
        .ok_or("expected a finite HUD scale from 0.5 to 3.0")
}

impl Cli {
    pub fn hud_options(&self, config: &AppConfig) -> overlay::HudOptions {
        let ui = &config.ui;
        overlay::HudOptions {
            share_annotations: ui.share_annotations,
            top_offset: self.hud_top_offset,
            scale: self.hud_scale.or(ui.hud_scale),
            anchor: self.hud_anchor.unwrap_or(ui.hud_anchor),
            style: self.hud_style.unwrap_or(ui.hud_style),
            skin: self.skin.clone().unwrap_or_else(|| ui.skin.clone()),
            locale: self
                .locale
                .or_else(|| ui.locale.as_deref().and_then(Locale::from_tag))
                .unwrap_or_else(Locale::detect_system),
            monitor_id: config.control.monitor_id.clone(),
        }
    }
}
#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Print the settings file with its defaults filled in.
    Show,
    /// Preview the unified diff or apply it after saving a private backup.
    #[command(group(clap::ArgGroup::new("operation").required(true).args(["preview", "apply"])))]
    Migrate {
        /// Show the changes without writing them.
        #[arg(long)]
        preview: bool,
        /// Write the changes and keep a backup.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(clap::Args)]
pub struct ProviderFields {
    /// Kind of provider, such as anthropic, ollama or openai-compat.
    #[arg(long)]
    kind: Option<String>,
    /// Wire protocol, if it differs from the usual one for this kind.
    #[arg(long)]
    protocol: Option<String>,
    /// Address of the service.
    #[arg(long, value_name = "URL")]
    endpoint: Option<String>,
    /// Model to request.
    #[arg(long)]
    model: Option<String>,
    /// Environment variable that holds the API key.
    #[arg(long, value_name = "VARIABLE")]
    api_key_env: Option<String>,
    /// Name of a key saved with `deskdive credential set`.
    #[arg(long, value_name = "NAME")]
    credential_name: Option<String>,
    /// Ask the model to think before it answers.
    #[arg(long, action = clap::ArgAction::Set)]
    thinking: Option<bool>,
}

#[derive(Subcommand)]
pub enum ProviderCommand {
    /// List providers and the role each one has.
    List,
    /// Add a provider.
    Add {
        /// Your name for the provider.
        name: String,
        #[command(flatten)]
        fields: ProviderFields,
    },
    /// Change a provider. Fields you leave out stay as they are.
    Edit {
        /// Provider to change.
        name: String,
        /// New name for it.
        #[arg(long, value_name = "NAME")]
        rename: Option<String>,
        #[command(flatten)]
        fields: ProviderFields,
    },
    /// Remove a provider that no role uses.
    Remove {
        /// Provider to remove.
        name: String,
    },
    /// Choose the provider for a role.
    Route {
        /// Role to assign.
        #[arg(value_parser = ["speech", "brain", "decide", "motor", "verify"])]
        role: String,
        /// Provider that takes the role.
        provider: String,
        /// Model for this role only.
        #[arg(long)]
        model: Option<String>,
    },
    /// Check connectivity without sending credentials.
    Test {
        /// Provider to test.
        name: String,
        /// Test it with the model of this role.
        #[arg(long, value_parser = ["speech", "brain", "decide", "motor", "verify"])]
        role: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum CredentialCommand {
    /// List the names of saved keys, never their values.
    List,
    /// Read a single secret from standard input, never from process arguments.
    Set {
        /// Name to save the key under.
        name: String,
        /// Read the key from standard input.
        #[arg(long)]
        stdin: bool,
    },
    /// Delete a saved key.
    Remove {
        /// Name of the key to delete.
        name: String,
    },
}

#[derive(Subcommand)]
pub enum DaemonCommand {
    /// Run the daemon in this terminal.
    Run,
    /// Start the daemon in the background.
    Start,
    /// Stop the daemon.
    Stop,
    /// Show the session, its settings and who is acting.
    Status,
    /// Print recent log lines.
    Logs,
    /// Start DeskDive at login, and again after a crash.
    #[cfg(target_os = "macos")]
    Enable,
    /// No longer start DeskDive at login.
    #[cfg(target_os = "macos")]
    Disable,
}
#[derive(Subcommand, Default)]
pub enum MemoryCommand {
    /// Print the saved entries.
    #[default]
    List,
    /// Save an entry.
    Add {
        /// Text to remember.
        entry: String,
    },
    /// Delete an entry.
    Forget {
        /// Position of the entry in the list.
        index: usize,
    },
    /// Open the memory file in an editor.
    Edit {
        /// Editor to use. Defaults to EDITOR.
        #[arg(long, value_name = "COMMAND")]
        editor: Option<String>,
    },
    /// Read the memory file again after changing it by hand.
    Reload,
}
#[derive(Subcommand)]
pub enum SessionCommand {
    /// Show the session, its settings and who is acting.
    Status,
    /// Clear the conversation and start again.
    Reset,
    /// Pause every action.
    Pause,
    /// Allow actions again after a pause.
    Resume,
    /// Stop the session.
    Stop,
}
#[derive(Subcommand)]
pub enum RecordCommand {
    #[command(about = I18nCatalog::detect().text(MsgKey::RecStart))]
    Start,
    #[command(about = I18nCatalog::detect().text(MsgKey::RecStop))]
    Stop,
    #[command(about = I18nCatalog::detect().text(MsgKey::CliStatus))]
    Status,
}
#[derive(Subcommand, Default)]
pub enum UplinkCommand {
    /// List agents and their running job.
    #[default]
    List,
    /// Give an agent a task.
    Prompt {
        /// Agent to ask.
        name: String,
        /// Task in plain words.
        text: String,
    },
    /// Cancel a running job.
    Cancel {
        /// Job to cancel, as shown by list.
        job_ref: uuid::Uuid,
    },
    #[command(about = I18nCatalog::detect().text(MsgKey::UplinkSteer))]
    Steer {
        /// Job to steer, as shown by list.
        job_ref: uuid::Uuid,
        /// Message for the agent.
        text: String,
    },
    #[command(about = I18nCatalog::detect().text(MsgKey::UplinkProgress))]
    Progress {
        /// Job to read, as shown by list.
        job_ref: uuid::Uuid,
        /// Show only entries after this number.
        #[arg(long, default_value_t = 0, value_name = "SEQ")]
        after: u64,
        /// Show at most this many entries.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum BareLaunchAction {
    Ui,
    Usage,
}
pub fn decide_bare_launch(stdin_tty: bool, stdout_tty: bool) -> BareLaunchAction {
    if stdin_tty && stdout_tty {
        BareLaunchAction::Ui
    } else {
        BareLaunchAction::Usage
    }
}
pub fn bare_command() -> Result<Command, ExitStatusCode> {
    use std::io::IsTerminal;
    match decide_bare_launch(io::stdin().is_terminal(), io::stdout().is_terminal()) {
        BareLaunchAction::Ui => Ok(Command::Ui),
        BareLaunchAction::Usage => {
            eprintln!("usage: deskdive <command> [options] (see --help)");
            Err(ExitStatusCode::Usage)
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitStatusCode {
    Ok = 0,
    Runtime = 1,
    Usage = 2,
    Config = 3,
    Unavailable = 4,
    Blocked = 5,
    SigInt = 130,
    SigTerm = 143,
}
impl From<ExitStatusCode> for std::process::ExitCode {
    fn from(code: ExitStatusCode) -> Self {
        Self::from(code as u8)
    }
}
impl ExitStatusCode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Runtime => "runtime",
            Self::Usage => "usage",
            Self::Config => "config",
            Self::Unavailable => "unavailable",
            Self::Blocked => "blocked",
            Self::SigInt => "interrupted",
            Self::SigTerm => "terminated",
        }
    }
}

pub fn machine_error(code: ExitStatusCode) -> String {
    format!("error: {}", code.name())
}
pub fn write_json(mut writer: impl Write, data: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut writer, data)?;
    writeln!(writer)
}
pub fn print_result(data: &impl Serialize, json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if json {
        return write_json(out, data);
    }
    let value = serde_json::to_value(data)?;
    fn fields(out: &mut impl Write, v: &serde_json::Value) -> io::Result<()> {
        match v {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    write!(out, "{k:<24} ")?;
                    fields(out, v)?;
                }
            }
            serde_json::Value::Array(rows) => {
                writeln!(out)?;
                for row in rows {
                    fields(out, row)?;
                }
            }
            serde_json::Value::String(s) => writeln!(out, "{}", s.replace(char::is_control, " "))?,
            _ => writeln!(out, "{v}")?,
        }
        Ok(())
    }
    fields(&mut out, &value)
}

fn field_label(parent: &str, key: &str) -> Option<MsgKey> {
    use MsgKey::*;
    // Map entries here are operator-chosen names, even when one is "model".
    if matches!(parent, "providers" | "uplinks") {
        return None;
    }
    Some(match key {
        "state" => CliLabelState,
        "pid" => CliLabelPid,
        "logs" => CliLabelLogs,
        "host" => CliLabelHost,
        "path" | "registered" => CliLabelPath,
        "changed" => CliLabelChanged,
        "backup" => CliLabelBackup,
        "profile" => CliLabelProfile,
        "entries" => CliLabelEntries,
        "job" | "job_ref" | "active_job" => CliLabelJob,
        "route" | "active_route" => CliLabelRoute,
        "recording" => CliLabelRecording,
        "elapsed_secs" => CliLabelElapsed,
        "last_file" => CliLabelFile,
        "output_dir" => CliLabelDirectory,
        "include_hud" => RecIncludeHud,
        "max_disk_mb" => RecDiskLimit,
        "error" | "error_code" => CliLabelError,
        "detail" | "error_detail" => CliLabelDetail,
        "status" => CliStatus,
        "provider" => CliProvider,
        "model" => CliModel,
        "role" => CliRole,
        "result" => CliResult,
        "session" => LiveSession,
        "settings" => TabSettings,
        "memory" => TabMemory,
        "credentials" => CliCredentials,
        "providers" => ModelsProviders,
        "routing" => ModelsRoles,
        "brain" => RoleBrain,
        "speech" => RoleSpeech,
        "decide" => RoleDecide,
        "motor" => RoleMotor,
        "verify" => RoleVerify,
        "name" => ModelsName,
        "endpoint" => ModelsEndpoint,
        "protocol" => ModelsProtocol,
        "uplinks" => ModelsUplinks,
        "locale" => PanelLanguage,
        "mode" | "execution_mode" => PanelMode,
        "pacing" => PanelPacing,
        "skin" => PanelSkin,
        "hud_style" => HudStyle,
        "hud_anchor" => HudAnchor,
        "hud_scale" => DoctorCheckHudScale,
        _ => return None,
    })
}

pub fn print_result_localized(data: &impl Serialize, json: bool, locale: Locale) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if json {
        return write_json(out, data);
    }
    fn fields(
        out: &mut impl Write,
        value: &serde_json::Value,
        catalog: I18nCatalog,
        parent: &str,
        indent: usize,
    ) -> io::Result<()> {
        use serde_json::Value;
        use unicode_width::UnicodeWidthStr;
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    let label = field_label(parent, key).map_or(key.as_str(), |k| catalog.text(k));
                    write!(out, "{:indent$}{label}", "")?;
                    if value.is_object() || value.is_array() {
                        writeln!(out)?;
                        fields(out, value, catalog, key, indent + 2)?;
                    } else {
                        let pad = 24_usize.saturating_sub(label.width());
                        write!(out, "{:pad$} ", "")?;
                        fields(out, value, catalog, key, indent)?;
                    }
                }
            }
            Value::Array(rows) => {
                for row in rows {
                    if !row.is_object() {
                        write!(out, "{:indent$}", "")?;
                    }
                    fields(out, row, catalog, "", indent)?;
                }
            }
            Value::Bool(b) => {
                let key = if *b {
                    MsgKey::CliLabelYes
                } else {
                    MsgKey::CliLabelNo
                };
                writeln!(out, "{}", catalog.text(key))?;
            }
            Value::String(s) => writeln!(out, "{}", s.replace(char::is_control, " "))?,
            _ => writeln!(out, "{value}")?,
        }
        Ok(())
    }
    let value = serde_json::to_value(data)?;
    let catalog = I18nCatalog::new(locale);
    if value.get("steered").is_some() || value.get("uplink_progress").is_some() {
        return management::print_uplink(&mut out, serde_json::from_value(value)?, catalog);
    }
    if let Some(lines) = summary(&value, catalog) {
        return lines.iter().try_for_each(|line| writeln!(out, "{line}"));
    }
    fields(&mut out, &value, catalog, "", 0)
}

/// Readable forms of the results people ask for most. Anything else keeps the
/// generic field list, and so does a shape that a newer daemon has changed.
fn summary(value: &serde_json::Value, catalog: I18nCatalog) -> Option<Vec<String>> {
    use serde_json::{Value, from_value};
    if let Value::String(outcome) = value {
        return connect_text(outcome).map(|key| vec![catalog.text(key).into()]);
    }
    if value.get("status").is_some_and(Value::is_object) {
        return match from_value(value.clone()) {
            Ok(IpcResponse::Status(status)) => Some(status_lines(&status, catalog)),
            _ => None,
        };
    }
    if value.get("known_micro_usd").is_some() {
        return Some(usage_lines(&from_value(value.clone()).ok()?, catalog));
    }
    if value.is_array() {
        let records: Vec<HistoryRecord> = from_value(value.clone()).ok()?;
        if records.is_empty() {
            return Some(vec![catalog.text(MsgKey::CliNoHistory).into()]);
        }
        let line = |record| tui::dated_history_line(record, catalog.locale);
        return Some(records.iter().map(line).collect());
    }
    None
}

fn connect_text(outcome: &str) -> Option<MsgKey> {
    Some(match outcome {
        "added" | "updated" => MsgKey::CliConnected,
        "already_connected" => MsgKey::CliAlreadyConnected,
        "removed" => MsgKey::CliDisconnected,
        "already_disconnected" => MsgKey::CliAlreadyDisconnected,
        _ => return None,
    })
}

fn labelled(label: &str, value: &str) -> String {
    use unicode_width::UnicodeWidthStr;
    let pad = 24_usize.saturating_sub(label.width());
    let value = value.replace(char::is_control, " ");
    format!("{label}{:pad$} {value}", "")
}

fn status_lines(status: &DaemonStatus, catalog: I18nCatalog) -> Vec<String> {
    use MsgKey::*;
    let t = |key| catalog.text(key);
    let row = |label, value: &str| labelled(t(label), value);
    let settings = &status.settings;
    let mut lines = vec![row(CliLabelState, t(tui::state_key(status.session.state)))];
    if let Some(cause) = status.session.pause_cause {
        lines.push(row(CliLabelDetail, t(cause.message_key())));
    }
    if let Some(names) = tui::missing_access(status) {
        lines.push(t(LiveNeedsAccess).replace("{names}", &names));
    }
    let route = status.active_route.as_deref().unwrap_or(t(PanelRouteNone));
    lines.extend([
        row(LiveControl, t(tui::owner_key(status.grant_owner))),
        row(LiveActiveRoute, route),
        row(PanelMode, t(tui::mode_keys(settings.mode).0)),
        row(PanelPacing, t(tui::pacing_key(settings.pacing))),
        row(RecRow, &status.recording.ui_status(t)),
    ]);
    if let Some(state) = status.watch.ui_state() {
        lines.push(row(WatchRow, t(state)));
    }
    if settings.muted {
        lines.push(row(RoleSpeech, t(PanelMicOff)));
    }
    if status.active_jobs > 0 {
        lines.push(t(PanelJobs).replace("{count}", &status.active_jobs.to_string()));
    }
    if status.permission_pending {
        lines.push(t(CardAgentPerm).into());
    }
    if let Some(instance) = &status.instance {
        lines.push(row(CliLabelPid, &instance.pid.to_string()));
    }
    lines
}

fn usage_lines(usage: &UsageSummary, catalog: I18nCatalog) -> Vec<String> {
    use MsgKey::*;
    let row = |label, value: &str| labelled(catalog.text(label), value);
    if usage.records == 0 {
        return vec![row(UsageRecords, "0")];
    }
    let price = |amount, unknown| tui::price_text(amount, unknown, catalog.locale);
    let mut lines = vec![
        row(
            UsageCost,
            &price(usage.known_micro_usd, usage.has_unknown_pricing),
        ),
        row(UsageRecords, &usage.records.to_string()),
        row(UsageInput, &usage.input_tokens.to_string()),
        row(UsageCached, &usage.cached_tokens.to_string()),
        row(UsageOutput, &usage.output_tokens.to_string()),
        row(UsageImagesSent, &usage.images_sent.to_string()),
    ];
    for route in &usage.by_route {
        let role = field_label("", &route.role).map_or(route.role.as_str(), |k| catalog.text(k));
        let cost = price(route.known_micro_usd, route.has_unknown_pricing);
        lines.push(labelled(
            role,
            &format!("{} / {}   {cost}", route.provider, route.model),
        ));
    }
    lines
}

pub fn report_error(code: ExitStatusCode) -> std::process::ExitCode {
    eprintln!("{}", machine_error(code));
    code.into()
}

pub async fn dispatch_session(
    ipc: &dyn DaemonIpc,
    action: SessionCommand,
) -> io::Result<IpcResponse> {
    ipc.request(match action {
        SessionCommand::Status => IpcRequest::StatusCurrent,
        SessionCommand::Pause => IpcRequest::Pause,
        SessionCommand::Resume => IpcRequest::Resume,
        SessionCommand::Stop => IpcRequest::Stop,
        SessionCommand::Reset => IpcRequest::ResetSession,
    })
    .await
}
pub async fn dispatch_record(
    ipc: &dyn DaemonIpc,
    action: RecordCommand,
) -> io::Result<IpcResponse> {
    ipc.request(match action {
        RecordCommand::Start => IpcRequest::RecordStart,
        RecordCommand::Stop => IpcRequest::RecordStop,
        RecordCommand::Status => IpcRequest::RecordStatus,
    })
    .await
}
pub async fn dispatch_uplink(
    ipc: &dyn DaemonIpc,
    action: UplinkCommand,
) -> io::Result<IpcResponse> {
    ipc.request(match action {
        UplinkCommand::List => IpcRequest::UplinkList,
        UplinkCommand::Prompt { name, text } => IpcRequest::UplinkPrompt { name, text },
        UplinkCommand::Cancel { job_ref } => IpcRequest::UplinkCancel {
            job_ref: JobRef(job_ref),
        },
        UplinkCommand::Steer { job_ref, text } => IpcRequest::UplinkSteer {
            job_ref: JobRef(job_ref),
            text,
        },
        UplinkCommand::Progress {
            job_ref,
            after,
            limit,
        } => IpcRequest::UplinkProgress {
            job_ref: JobRef(job_ref),
            after_seq: after,
            limit,
        },
    })
    .await
}
pub async fn dispatch_memory(
    ipc: &dyn DaemonIpc,
    store: &MemoryStore,
    action: MemoryCommand,
) -> io::Result<IpcResponse> {
    let snapshot = store.load()?;
    let profile = Some(snapshot.profile);
    let request = match action {
        MemoryCommand::List => IpcRequest::MemoryRead { profile },
        MemoryCommand::Add { entry } => IpcRequest::MemoryAppend { profile, entry },
        MemoryCommand::Forget { index } => IpcRequest::MemoryForget {
            profile,
            revision: Some(snapshot.revision),
            index,
        },
        MemoryCommand::Edit { editor } => {
            let editor = editor
                .or_else(|| std::env::var("EDITOR").ok())
                .ok_or_else(|| io::Error::other("set EDITOR or --editor"))?;
            store.edit_in_editor(&editor)?;
            IpcRequest::MemoryReload
        }
        MemoryCommand::Reload => IpcRequest::MemoryReload,
    };
    match ipc.request(request.clone()).await {
        // No listener means no mutation could have been sent. Never replay
        // a request after an ambiguous timeout or transport failure.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            let saved = match request {
                IpcRequest::MemoryAppend { entry, .. } => store.append(&entry)?,
                IpcRequest::MemoryForget {
                    revision, index, ..
                } => store.forget(revision, index)?,
                IpcRequest::MemoryRead { .. } | IpcRequest::MemoryReload => store.load()?,
                _ => unreachable!(),
            };
            Ok(IpcResponse::Memory {
                profile: saved.profile,
                revision: saved.revision,
                entries: saved.text.lines().map(str::to_owned).collect(),
            })
        }
        result => result,
    }
}
pub fn dispatch_usage(ledger: &JsonlLedger, days: usize) -> io::Result<UsageSummary> {
    ledger.usage_summary(days)
}
pub fn dispatch_history(ledger: &JsonlLedger, days: usize) -> io::Result<Vec<HistoryRecord>> {
    ledger.history_records(days)
}
pub fn dispatch_connect(
    host: HostKind,
    binary: Option<&Path>,
    path: Option<&Path>,
) -> io::Result<ConnectOutcome> {
    match binary {
        Some(bin) => connect::connect(host, bin, path),
        None => connect::disconnect(host, path),
    }
}
pub async fn dispatch_self_check(
    desktop: &dyn DesktopBackend,
    overlay: &dyn Overlay,
) -> Result<HudSelfCheck, OverlayError> {
    diagnostics::hud_self_check(desktop, overlay).await
}

mod management;
pub use management::{
    DaemonProcess, ManagementError, dispatch_config, dispatch_credentials, dispatch_daemon,
    dispatch_management, dispatch_provider, ipc_error_exit, ipc_output, ipc_reason,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(value: serde_json::Value) -> String {
        summary(&value, I18nCatalog::new(Locale::En))
            .unwrap_or_default()
            .join("\n")
    }

    #[test]
    fn common_results_read_as_text_and_unknown_shapes_keep_the_field_list() {
        let status = text(json!({"status": {
            "session": {"state":"paused", "session_id":"private", "generation_id":1,
                        "scene_revision":0, "next_seq":1, "pause_cause":"physical_takeover"},
            "settings": {"mode":"standard"},
            "grant_owner": "mcp",
        }}));
        assert!(
            status.contains("Acting now               Agent (MCP)"),
            "{status}"
        );
        assert!(status.contains("No model bound"), "{status}");
        assert!(!status.contains("private") && !status.contains("scene_revision"));

        let usage = UsageSummary {
            records: 3,
            input_tokens: 1200,
            known_micro_usd: 2500,
            ..Default::default()
        };
        let usage = text(json!(usage));
        assert!(
            usage.contains("0.0025 USD") && usage.contains("1200"),
            "{usage}"
        );
        // The range is up to the caller, so an empty one must not say "today".
        let unused = text(json!(UsageSummary::default()));
        assert!(unused.starts_with("Records ") && unused.ends_with(" 0"));
        assert_eq!(text(json!([])), "No recorded runs.");
        assert_eq!(
            text(json!("already_connected")),
            "DeskDive is already registered."
        );

        for other in [
            json!("accepted"),
            json!({"pid": 42}),
            json!({"status": "issues"}),
            json!({"status": {"session": "from the future"}}),
            json!({"recording": {"state": "off"}}),
        ] {
            assert!(
                summary(&other, I18nCatalog::new(Locale::En)).is_none(),
                "{other}"
            );
        }
    }
}
