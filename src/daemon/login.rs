//! Opt-in start at login through a LaunchAgent.
use std::{ffi::OsStr, io, path::PathBuf, process::Command};

const LABEL: &str = "io.github.lymvista.deskdive.daemon";

fn agent_path() -> io::Result<PathBuf> {
    let home = std::env::home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Home directory unavailable"))?;
    Ok(home.join(format!("Library/LaunchAgents/{LABEL}.plist")))
}

/// launchd starts the daemon again when it exits with an error.
pub fn managed() -> bool {
    std::env::var_os("XPC_SERVICE_NAME").as_deref() == Some(OsStr::new(LABEL))
}

fn agent(arguments: &[String], log: &str) -> String {
    let string = |text: &str| {
        let text = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!("<string>{text}</string>")
    };
    let arguments: String = arguments.iter().map(|a| string(a)).collect();
    let log = string(log);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array>{arguments}</array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>ProcessType</key><string>Interactive</string>
<key>StandardOutPath</key>{log}
<key>StandardErrorPath</key>{log}
</dict>
</plist>
"#
    )
}

fn launchctl(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("/bin/launchctl").args(arguments).output()?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!("launchctl: {}", reason.trim())))
}

/// The command in `launchctl print`, one argument to a line.
fn runs(job: &str, arguments: &[String]) -> bool {
    job.lines()
        .map(str::trim)
        .skip_while(|line| *line != "arguments = {")
        .skip(1)
        .take_while(|line| *line != "}")
        .eq(arguments.iter().map(|argument| argument.trim()))
}

/// `arguments` starts with the absolute path of the executable. Also returns
/// whether launchd uses them already. Replacing a loaded job would stop the
/// daemon in the middle of its work, so otherwise they wait for the next login.
pub fn enable(arguments: &[String], log: &str) -> io::Result<(PathBuf, bool)> {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    let path = agent_path()?;
    std::fs::create_dir_all(path.parent().expect("agent directory"))?;
    std::fs::write(&path, agent(arguments, log))?;
    let domain = format!("gui/{}", unsafe { getuid() });
    let current = match launchctl(&["print", &format!("{domain}/{LABEL}")]) {
        Ok(job) => runs(&job, arguments),
        Err(_) => {
            launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
            true
        }
    };
    Ok((path, current))
}

/// Leaves a running daemon alone. False if it was not enabled.
pub fn disable() -> io::Result<bool> {
    match std::fs::remove_file(agent_path()?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_loaded_job_with_other_arguments_is_not_current() {
        let job = "gui/501/x = {\n\tstate = running\n\n\tprogram = /b\n\targuments = {\n\t\t/b\n\t\tdaemon\n\t\trun\n\t}\n\tpid = 1\n}\n";
        let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert!(super::runs(job, &words("/b daemon run")));
        assert!(!super::runs(job, &words("/b --config /c daemon run")));
        assert!(!super::runs("", &words("/b daemon run")));
    }

    #[test]
    fn launch_agent_is_a_valid_property_list_that_restarts_only_after_a_failure() {
        use std::{io::Write, process::*};
        let text = super::agent(
            &["/Apps & <Tools>/deskdive".into(), "daemon".into()],
            "/log",
        );
        let mut lint = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        lint.stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let output = lint.wait_with_output().unwrap();
        let agent: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(agent["ProgramArguments"][0], "/Apps & <Tools>/deskdive");
        assert_eq!(agent["KeepAlive"]["SuccessfulExit"], false);
    }
}
