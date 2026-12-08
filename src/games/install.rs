use std::path::PathBuf;

use windows::Win32::Foundation::{CloseHandle, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

const TASK: &str = "Moonlet\\Games helper";

pub fn helper_path() -> Option<PathBuf> {
    let base = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles"))?;
    Some(
        PathBuf::from(base)
            .join("Moonlet")
            .join("moonlet-games.exe"),
    )
}

fn run_hidden(command: &str) -> Option<u32> {
    let mut line: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup,
            &mut info,
        )
        .ok()?;
        let waited = WaitForSingleObject(info.hProcess, 15_000);
        let mut code = 1;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        let _ = CloseHandle(info.hThread);
        (waited == WAIT_OBJECT_0).then_some(code)
    }
}

pub fn installed() -> bool {
    helper_path().is_some_and(|p| p.exists())
}

pub fn start_helper() {
    std::thread::spawn(|| run_hidden(&format!("schtasks.exe /Run /TN \"{TASK}\"")));
}

pub fn request(owner: Option<HWND>) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    unsafe {
        ShellExecuteW(
            owner,
            w!("runas"),
            &HSTRING::from(exe.as_os_str()),
            w!("--games-install"),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn task_xml(helper: &str, user: &str) -> String {
    let helper = xml_escape(helper);
    let user = xml_escape(user);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Moonlet: FPS counter for the Games module (runs only while a game is running).</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{helper}</Command>
      <Arguments>--games-helper</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn install() -> bool {
    let (Some(helper), Ok(exe)) = (helper_path(), std::env::current_exe()) else {
        return false;
    };
    let _ = run_hidden("taskkill.exe /F /IM moonlet-games.exe");
    if let Some(dir) = helper.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    if std::fs::copy(&exe, &helper).is_err() {
        return false;
    }
    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(domain), Ok(name)) => format!("{domain}\\{name}"),
        (_, Ok(name)) => name,
        _ => return false,
    };
    let xml = task_xml(&helper.to_string_lossy(), &user);
    let mut bytes = vec![0xFF, 0xFE];
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let file = std::env::temp_dir().join("moonlet-games-task.xml");
    if std::fs::write(&file, bytes).is_err() {
        return false;
    }
    let created = run_hidden(&format!(
        "schtasks.exe /Create /TN \"{TASK}\" /XML \"{}\" /F",
        file.display()
    ));
    let _ = std::fs::remove_file(&file);
    created == Some(0)
}

pub fn uninstall() {
    let _ = run_hidden(&format!("schtasks.exe /Delete /TN \"{TASK}\" /F"));
    let _ = run_hidden("taskkill.exe /F /IM moonlet-games.exe");
    if let Some(helper) = helper_path() {
        let _ = std::fs::remove_file(&helper);
        if let Some(dir) = helper.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_xml_escapes_paths() {
        let xml = task_xml("C:\\Program Files\\Moonlet\\moonlet-games.exe", "PC\\A&B");
        assert!(xml.contains("<Command>C:\\Program Files\\Moonlet\\moonlet-games.exe</Command>"));
        assert!(xml.contains("<UserId>PC\\A&amp;B</UserId>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
    }
}
