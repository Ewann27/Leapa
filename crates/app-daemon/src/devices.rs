//! Windows one-shot dialogs for the Settings dashboard (Slice 4b):
//! active render-endpoint enumeration and the native folder picker.
//! Both run COM on the calling thread (the daemon spawns a worker for the
//! modal folder dialog so the capture loop keeps running).

use core_types::OutputDeviceInfo;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    SIGDN_FILESYSPATH,
};
use windows::core::{GUID, HSTRING};

/// CLSID_MMDeviceEnumerator (not exported as a const by windows 0.101).
fn clsid_mm_device_enumerator() -> GUID {
    GUID::from_u128(0xbcde_0395_e52f_467c_8e3d_c457_9291_692e)
}

/// `PKEY_Device_FriendlyName` ({a45c254e-df1c-4efd-8020-67d146a850e0}, 14).
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c_254e_df1c_4efd_8020_67d1_46a8_50e0),
    pid: 14,
};

/// Enumerate ACTIVE render (output) endpoints, default device first.
/// Never panics: on any COM failure returns an empty list.
pub fn list_output_devices() -> Vec<OutputDeviceInfo> {
    let mut out: Vec<OutputDeviceInfo> = Vec::new();
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = init.is_ok();
        let enumerator: windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&clsid_mm_device_enumerator(), None, CLSCTX_INPROC_SERVER);
        if let Ok(enumerator) = enumerator {
            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
                .and_then(|d| device_id(&d));
            if let Ok(coll) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
                let count = coll.GetCount().unwrap_or(0);
                for i in 0..count {
                    let Ok(dev) = coll.Item(i) else { continue };
                    let Some(id) = device_id(&dev) else { continue };
                    let name = friendly_name(&dev).unwrap_or_else(|| "Output device".into());
                    out.push(OutputDeviceInfo {
                        is_default: default_id.as_deref() == Some(id.as_str()),
                        id,
                        name,
                    });
                }
            }
        }
        if should_uninit {
            CoUninitialize();
        }
    }
    // Default endpoint first, then alphabetical by name for a stable list.
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn device_id(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let p = dev.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s
    }
}

fn friendly_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store: IPropertyStore = dev.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        prop_string(&pv)
    }
}

fn prop_string(pv: &PROPVARIANT) -> Option<String> {
    unsafe {
        let vt = pv.Anonymous.Anonymous.vt.0 as u32;
        match vt {
            31 => {
                // VT_LPWSTR
                let p = pv.Anonymous.Anonymous.Anonymous.pwszVal;
                if p.is_null() {
                    None
                } else {
                    p.to_string().ok()
                }
            }
            8 => {
                // VT_BSTR
                let b = &pv.Anonymous.Anonymous.Anonymous.bstrVal;
                let s = b.display().to_string();
                if s.is_empty() { None } else { Some(s) }
            }
            _ => None,
        }
    }
}

/// Show the native "pick a folder" dialog (STA). Returns the chosen filesystem
/// path, or `None` when the user cancels. Must be called from a dedicated
/// thread, never from the capture loop (the dialog is modal).
pub fn pick_folder(title: &str) -> Option<String> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = init.is_ok();
        let result = (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let _ = dialog.SetTitle(&HSTRING::from(title));
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
            s
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_devices_enumerate_without_panicking() {
        // On a CI box without audio hardware this is simply empty; on a desktop
        // there is at least the active output. Either way: no panic, ids unique.
        let devs = list_output_devices();
        let mut seen = std::collections::HashSet::new();
        for d in &devs {
            assert!(!d.id.is_empty());
            assert!(seen.insert(d.id.clone()), "duplicate device id");
        }
        assert!(devs.iter().filter(|d| d.is_default).count() <= 1);
    }
}
