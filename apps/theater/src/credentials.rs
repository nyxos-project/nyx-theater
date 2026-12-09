//! Secret Service storage, following Git's dedicated secret-tool credentials.
use nyx_media_model::ProviderError;
use nyx_media_model::Secret;
use std::{
    io::Write,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, ProviderError>;
fn failure() -> ProviderError {
    ProviderError::Failed("Unlock the desktop keyring and make sure libsecret is installed".into())
}
fn missing_or_failed(output: &Output) -> ProviderError {
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.to_ascii_lowercase().contains("locked") && !stderr.to_ascii_lowercase().contains("cannot") {
            return ProviderError::AuthenticationRequired;
        }
    }
    failure()
}
fn tool(verb: &str, provider: &str, address: &str) -> Command {
    let mut command = Command::new("secret-tool");
    command.arg(verb);
    if verb == "store" {
        command.arg(format!("--label=Theater {provider} server"));
    }
    command.args(["application", "nyx-theater", "provider", provider, "server", address]).stderr(Stdio::null());
    command
}
fn wait_output(mut child: Child, limit: Duration) -> Result<Output> {
    let stdout = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let stderr = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
                let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
                return Ok(Output { status, stdout: out, stderr: err });
            }
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProviderError::Failed(
                    "The desktop keyring did not respond. Unlock it, then retry the connection.".into(),
                ));
            }
        }
    }
}
pub fn save(address: &str, secret: &Secret) -> Result<()> {
    save_for("plex", address, secret)
}
pub fn save_for(provider: &str, address: &str, secret: &Secret) -> Result<()> {
    let mut child =
        tool("store", provider, address).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|_| failure())?;
    let mut input = child.stdin.take().ok_or_else(failure)?;
    let write = input.write_all(secret.expose().as_bytes());
    drop(input);
    let status = wait_output(child, Duration::from_secs(60))?.status;
    write.map_err(|_| failure())?;
    if status.success() { Ok(()) } else { Err(failure()) }
}
pub fn load(address: &str) -> Result<Secret> {
    load_for("plex", address)
}
/// `AuthenticationRequired` when nothing is saved for `address` (secret-tool exits 1
/// silently), so a server that moved can be found again; keyring failures say so on stderr.
pub fn load_for(provider: &str, address: &str) -> Result<Secret> {
    let child = tool("lookup", provider, address)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failure())?;
    let output = wait_output(child, Duration::from_secs(8))?;
    if !output.status.success() {
        return Err(missing_or_failed(&output));
    }
    let value = String::from_utf8(output.stdout).map_err(|_| failure())?;
    Secret::new(value.trim_end_matches('\n').into())
}
pub fn delete(address: &str) -> Result<()> {
    delete_for("plex", address)
}
pub fn delete_for(provider: &str, address: &str) -> Result<()> {
    let child = tool("clear", provider, address).stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|_| failure())?;
    let status = wait_output(child, Duration::from_secs(8))?.status;
    if status.success() { Ok(()) } else { Err(failure()) }
}

/// The Plex account token from signing in, kept so a server that moved can be found again.
const ACCOUNT: (&str, &str) = ("plex-account", "plex.tv");
pub fn save_account(secret: &Secret) -> Result<()> {
    save_for(ACCOUNT.0, ACCOUNT.1, secret)
}
pub fn load_account() -> Result<Secret> {
    load_for(ACCOUNT.0, ACCOUNT.1)
}
pub fn delete_account() -> Result<()> {
    delete_for(ACCOUNT.0, ACCOUNT.1)
}
pub fn save_seerr(address: &str, secret: &Secret) -> Result<()> {
    save_for("seerr", address, secret)
}
pub fn load_seerr(address: &str) -> Result<Secret> {
    load_for("seerr", address)
}
pub fn delete_seerr(address: &str) -> Result<()> {
    delete_for("seerr", address)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_stalled_credential_process_is_reaped() {
        let child = Command::new("sleep").arg("10").stdout(Stdio::piped()).spawn().unwrap();
        let start = Instant::now();
        assert!(wait_output(child, Duration::from_millis(30)).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
    }
    #[test]
    fn a_missing_token_asks_for_sign_in_and_a_keyring_error_does_not() {
        let output = |code: i32, stderr: &str| {
            Command::new("sh").args(["-c", &format!("printf '{stderr}' >&2; exit {code}")]).output().unwrap()
        };
        assert_eq!(missing_or_failed(&output(1, "")), ProviderError::AuthenticationRequired);
        assert_ne!(
            missing_or_failed(&output(1, "secret-tool: Cannot create an item in a locked collection")),
            ProviderError::AuthenticationRequired
        );
        assert_ne!(missing_or_failed(&output(2, "")), ProviderError::AuthenticationRequired);
    }
}
