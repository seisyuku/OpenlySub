use windows::core::{HSTRING, PCWSTR, Result, w};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW,
};

// Shared by every OpenlySub release and installation directory on this Windows machine.
const INSTANCE_NAME: PCWSTR = w!("Global\\OpenlySub.TranslationApp.7cf13567-e8af-42de-882d-581a76465a5a");
const LEGACY_INSTANCE_NAME: PCWSTR = w!("Global\\Jiyusub.TranslationApp.7cf13567-e8af-42de-882d-581a76465a5a");

pub(crate) struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn acquire(name: PCWSTR) -> Result<Option<Instance>> {
    unsafe {
        let mutex = CreateMutexW(None, false, name);
        let error = GetLastError();
        match mutex {
            Ok(handle) if error != ERROR_ALREADY_EXISTS => Ok(Some(Instance(handle))),
            Ok(handle) => {
                drop(Instance(handle));
                Ok(None)
            }
            // CreateMutexW requests full access. Another account's existing mutex can deny it.
            Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(None),
            Err(err) => Err(err),
        }
    }
}

fn acquire_app() -> Result<Option<(Instance, Instance)>> {
    let Some(legacy) = acquire(LEGACY_INSTANCE_NAME)? else {
        return Ok(None);
    };
    Ok(acquire(INSTANCE_NAME)?.map(|current| (legacy, current)))
}

pub(crate) fn start() -> Option<(Instance, Instance)> {
    unsafe {
        match acquire_app() {
            Ok(Some(instance)) => return Some(instance),
            Ok(None) => {}
            Err(err) => {
                let message = HSTRING::from(format!("無法確認翻譯 App 是否已在執行。\n{err}"));
                MessageBoxW(
                    None,
                    &message,
                    w!("OpenlySub"),
                    MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
                );
                std::process::exit(1);
            }
        }
        MessageBoxW(
            None,
            w!("同一時間只能執行一個翻譯 App。"),
            w!("OpenlySub"),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_and_allows_restart_after_release() {
        let name = HSTRING::from(format!("Global\\OpenlySub.InstanceTest.{}", std::process::id()));
        let name = PCWSTR(name.as_ptr());
        let first = acquire(name).unwrap().expect("first instance");
        assert!(acquire(name).unwrap().is_none());
        drop(first);
        assert!(acquire(name).unwrap().is_some());
    }
}
