use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const GIT_BASH: &str = "C:\\Program Files\\Git\\bin\\bash.exe";
const POWERSHELL_ARGS: [&str; 5] =
    ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"];
const POWERSHELL_PRELUDE: &str = "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
$OutputEncoding = [System.Text.Encoding]::UTF8; $ProgressPreference = 'SilentlyContinue'; \
$ErrorActionPreference = 'Continue'\n";
const POWERSHELL_EPILOGUE: &str =
    "\nif ($LASTEXITCODE -ne $null -and $LASTEXITCODE -ne 0) { exit $LASTEXITCODE } elseif (-not $?) { exit 1 }\n";

static CHOICE: RwLock<Option<Shell>> = RwLock::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Posix,
    PowerShell,
    Cmd,
    GitBash,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub raw: Option<String>,
    pub input: Option<String>,
}

impl Shell {
    pub const NAMES: [&'static str; 4] = ["powershell", "cmd", "bash", "gitbash"];

    pub fn parse(name: &str) -> Option<Shell> {
        match name.trim().to_ascii_lowercase().as_str() {
            "powershell" | "pwsh" | "ps" => Some(Shell::PowerShell),
            "cmd" | "cmd.exe" => Some(Shell::Cmd),
            "bash" | "sh" | "posix" => Some(Shell::Posix),
            "gitbash" | "git-bash" | "git bash" => Some(Shell::GitBash),
            _ => None,
        }
    }

    pub fn platform_default() -> Shell {
        if cfg!(windows) { Shell::PowerShell } else { Shell::Posix }
    }

    pub fn current() -> Shell {
        CHOICE.read().unwrap_or_else(|e| e.into_inner()).unwrap_or_else(Shell::platform_default)
    }

    pub fn set_choice(choice: Option<Shell>) {
        *CHOICE.write().unwrap_or_else(|e| e.into_inner()) = choice;
    }

    pub fn from_args(args: &serde_json::Value) -> Result<Shell, String> {
        match args.get("shell").and_then(serde_json::Value::as_str).map(str::trim) {
            None | Some("") => Ok(Shell::current()),
            Some(name) => Shell::parse(name).ok_or_else(|| {
                format!("unknown shell {name:?}; use one of {}", Shell::NAMES.join(", "))
            }),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shell::Posix => "bash",
            Shell::PowerShell => "powershell",
            Shell::Cmd => "cmd",
            Shell::GitBash => "gitbash",
        }
    }

    pub fn invocation(self, line: &str) -> Result<Invocation, String> {
        match self {
            Shell::Posix => {
                if cfg!(windows) {
                    return Err("this is Windows: use shell powershell, cmd or gitbash, not bash".into());
                }
                Ok(Invocation {
                    program: crate::sandbox::shell(),
                    args: vec!["-c".into(), line.into()],
                    raw: None,
                    input: None,
                })
            }
            Shell::GitBash => {
                let bash = git_bash().ok_or_else(|| format!("Git Bash is not installed at {GIT_BASH}"))?;
                Ok(Invocation { program: bash, args: vec!["-c".into(), line.into()], raw: None, input: None })
            }
            Shell::PowerShell => {
                let program = powershell().ok_or("neither pwsh.exe nor powershell.exe was found")?;
                let mut args: Vec<OsString> = POWERSHELL_ARGS.iter().map(Into::into).collect();
                args.push("-".into());
                let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, line.as_bytes());
                let input = format!(
                    "{POWERSHELL_PRELUDE}Invoke-Expression ([System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}')))\n{POWERSHELL_EPILOGUE}"
                );
                Ok(Invocation { program, args, raw: None, input: Some(input) })
            }
            Shell::Cmd => {
                let program = cmd_exe();
                Ok(Invocation {
                    program,
                    args: vec!["/d".into(), "/s".into(), "/c".into()],
                    raw: Some(format!("\"chcp 65001 >nul & {line}\"")),
                    input: None,
                })
            }
        }
    }

    pub fn guide(self) -> String {
        match self {
            Shell::Posix if cfg!(windows) => String::new(),
            Shell::Posix => "The command line is run by bash -c.".to_string(),
            Shell::PowerShell => "This is Windows and the shell is PowerShell, not bash and not WSL: \
use PowerShell syntax (Get-ChildItem, Get-Content, `$env:NAME`, `;` between commands, `if ($?)`; no `&&` or `||` \
in Windows PowerShell 5). Quote with single quotes for literal text (double a single quote inside) and double \
quotes to expand `$variables`; the escape character is the backtick, not the backslash. Paths may use `\\` or `/`. \
Output is UTF-8. Pass shell cmd for cmd.exe, where `&&` works, `%NAME%` expands and `^` escapes."
                .to_string(),
            Shell::Cmd => "This is Windows and the shell is cmd.exe (run as cmd /d /s /c), not bash and not WSL: \
use cmd syntax (dir, type, copy, `%NAME%`, `&` and `&&` between commands, `^` to escape, double quotes around \
paths with spaces). Single quotes are not quotes. Output is UTF-8."
                .to_string(),
            Shell::GitBash => "This is Windows and the shell is Git Bash (MSYS bash), not WSL: use bash syntax, \
with Windows paths written as /c/Users/name or C:/Users/name.".to_string(),
        }
    }
}

pub fn sandbox_note() -> &'static str {
    if cfg!(windows) {
        "There is no sandbox on Windows: commands run open, with the user's own permissions."
    } else {
        ""
    }
}

fn is_wsl_launcher(path: &Path) -> bool {
    let text = path.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    text.contains("\\windows\\system32\\bash.exe")
        || text.contains("\\windowsapps\\")
        || text.contains("\\windows\\sysnative\\bash.exe")
}

fn git_bash() -> Option<PathBuf> {
    let at = PathBuf::from(GIT_BASH);
    (at.is_file() && !is_wsl_launcher(&at)).then_some(at)
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"))
}

fn cmd_exe() -> PathBuf {
    let at = system_root().join("System32").join("cmd.exe");
    if at.is_file() { at } else { PathBuf::from("cmd.exe") }
}

fn powershell() -> Option<PathBuf> {
    if let Some(pwsh) = crate::spawn::resolve(Path::new("pwsh")).filter(|p| !is_wsl_launcher(p)) {
        return Some(pwsh);
    }
    let classic = system_root().join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    if classic.is_file() {
        return Some(classic);
    }
    crate::spawn::resolve(Path::new("powershell"))
}

pub fn git_bash_path() -> Option<PathBuf> {
    git_bash()
}

pub fn which_posix_bash_is_wsl(path: &Path) -> bool {
    is_wsl_launcher(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_names_parse_with_their_usual_aliases() {
        assert_eq!(Shell::parse("PowerShell"), Some(Shell::PowerShell));
        assert_eq!(Shell::parse("pwsh"), Some(Shell::PowerShell));
        assert_eq!(Shell::parse("cmd.exe"), Some(Shell::Cmd));
        assert_eq!(Shell::parse("git-bash"), Some(Shell::GitBash));
        assert_eq!(Shell::parse("bash"), Some(Shell::Posix));
        assert_eq!(Shell::parse("zsh"), None);
    }

    #[test]
    fn the_wsl_launcher_is_never_taken_for_bash() {
        assert!(is_wsl_launcher(Path::new("C:\\Windows\\System32\\bash.exe")));
        assert!(is_wsl_launcher(Path::new("c:/windows/system32/BASH.EXE")));
        assert!(is_wsl_launcher(Path::new("C:\\Users\\kiera\\AppData\\Local\\Microsoft\\WindowsApps\\bash.exe")));
        assert!(!is_wsl_launcher(Path::new("C:\\Program Files\\Git\\bin\\bash.exe")));
    }

    #[test]
    fn a_tool_argument_picks_the_shell_and_a_bad_one_is_refused() {
        let pick = |v: serde_json::Value| Shell::from_args(&v);
        assert_eq!(pick(serde_json::json!({"shell": "cmd"})), Ok(Shell::Cmd));
        assert_eq!(pick(serde_json::json!({})), Ok(Shell::current()));
        assert!(pick(serde_json::json!({"shell": "fish"})).unwrap_err().contains("powershell"));
    }

    #[test]
    fn the_guide_names_the_shell_and_its_quoting() {
        assert!(Shell::PowerShell.guide().contains("PowerShell") && Shell::PowerShell.guide().contains("backtick"));
        assert!(Shell::Cmd.guide().contains("cmd.exe") && Shell::Cmd.guide().contains("%NAME%"));
        assert!(Shell::GitBash.guide().contains("not WSL"));
    }

    #[cfg(windows)]
    #[test]
    fn powershell_gets_the_command_on_stdin_and_cmd_gets_it_raw() {
        let ps = Shell::PowerShell.invocation("Get-Date").unwrap();
        assert!(ps.input.unwrap().contains("FromBase64String"));
        assert_eq!(ps.args.last().unwrap(), "-");
        let cmd = Shell::Cmd.invocation("dir").unwrap();
        assert!(cmd.raw.unwrap().contains("dir"));
        assert!(Shell::Posix.invocation("ls").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_the_default_is_bash_dash_c() {
        assert_eq!(Shell::platform_default(), Shell::Posix);
        let inv = Shell::Posix.invocation("echo hi").unwrap();
        assert_eq!(inv.args, ["-c", "echo hi"]);
        assert!(inv.input.is_none());
    }
}
