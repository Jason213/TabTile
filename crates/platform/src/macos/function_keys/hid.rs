//! 实体键盘识别和功能键的逐设备写入校验。
use super::Mapping;
use crate::macos::hidprop::{HidService, array};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use std::ffi::c_void;
use std::ptr::NonNull;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IORegistryEntryIDMatching(id: u64) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: &CFString,
        alloc: *const c_void,
        options: u32,
    ) -> Option<NonNull<CFType>>;
    fn IOObjectRelease(obj: u32) -> i32;
}

fn physical_transport(transport: Option<&str>) -> bool {
    matches!(
        transport,
        Some("USB" | "Bluetooth" | "BluetoothLowEnergy" | "SPI" | "FIFO" | "I2C" | "AID" | "SPU")
    )
}

impl HidService {
    /// 服务过滤器未必公开全部属性，从同一 RegistryID 的驱动读取。
    fn registry_string(&self, key: &str) -> Option<String> {
        let key = CFString::from_str(key);
        // SAFETY: Matching 字典由 GetMatchingService 消费，服务句柄与属性各释放一次。
        let value = unsafe {
            let query = IORegistryEntryIDMatching(self.id);
            if query.is_null() {
                return None;
            }
            let entry = IOServiceGetMatchingService(0, query);
            if entry == 0 {
                return None;
            }
            let p = IORegistryEntryCreateCFProperty(entry, &key, std::ptr::null(), 0);
            IOObjectRelease(entry);
            CFRetained::from_raw(p?)
        };
        Some(value.downcast::<CFString>().ok()?.to_string())
    }

    pub(super) fn physical(&self) -> bool {
        let transport = self
            .string("Transport")
            .or_else(|| self.registry_string("Transport"));
        physical_transport(transport.as_deref())
    }

    pub(super) fn function_map(&self) -> Option<Vec<Mapping>> {
        super::mapping::function_map(&self.registry_string("FnFunctionUsageMap")?)
    }

    /// None 表示快照已改变或无法读取，未调用系统写入。Some(false) 表示写入未确认。
    pub(super) fn replace(&self, before: &[Mapping], after: &[Mapping]) -> Option<bool> {
        let value = array(after);
        replace_checked(before, after, || self.read(), || self.write(&value))
    }
}

fn replace_checked(
    before: &[Mapping],
    after: &[Mapping],
    mut read: impl FnMut() -> Option<Vec<Mapping>>,
    write: impl FnOnce() -> bool,
) -> Option<bool> {
    if read().as_deref() != Some(before) {
        return None;
    }
    let ok = write();
    let Some(mut actual) = read() else {
        return Some(false);
    };
    if !ok || actual.len() != after.len() {
        return Some(false);
    }
    if actual == after {
        return Some(true);
    }
    // 系统可能重排条目，重复条目的数量也必须一致。
    let mut expected = after.to_vec();
    actual.sort_unstable_by_key(|m| (m.src, m.dst));
    expected.sort_unstable_by_key(|m| (m.src, m.dst));
    Some(actual == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::hidprop::HidClient;

    #[test]
    fn checked_write_distinguishes_skipped_and_unverified_changes() {
        let a = Mapping { src: 1, dst: 2 };
        let b = Mapping { src: 3, dst: 4 };
        for mut snapshot in [None, Some(vec![b])] {
            let result = replace_checked(&[a], &[a, b], || snapshot.take(), || panic!("stale"));
            assert_eq!(result, None);
        }
        for (ok, wanted, result, verified) in [
            (false, [a, b], Some(vec![a, b]), false),
            (true, [a, b], None, false),
            (true, [a, b], Some(vec![a]), false),
            (true, [a, a], Some(vec![a, b]), false),
            (true, [a, b], Some(vec![b, a]), true),
        ] {
            let mut reads = [Some(vec![a]), result].into_iter();
            let checked = replace_checked(&[a], &wanted, || reads.next().unwrap(), || ok);
            assert_eq!(checked, Some(verified));
            assert_eq!(reads.len(), 0);
        }
    }

    #[test]
    fn only_known_keyboard_transports_can_add_mappings() {
        for transport in [None, Some(""), Some("Virtual"), Some("unknown")] {
            assert!(!physical_transport(transport));
        }
        for transport in ["USB", "Bluetooth", "BluetoothLowEnergy", "FIFO", "SPI"] {
            assert!(physical_transport(Some(transport)));
        }
    }

    /// 真机只读检查，普通测试不要求接入物理键盘。
    #[test]
    #[ignore = "requires a macOS keyboard with a top-row map"]
    fn inspect_physical_keyboards() {
        let client = HidClient::new().unwrap();
        let mut count = 0;
        for k in client.keyboards().unwrap() {
            if !k.physical() {
                continue;
            }
            let Some(entries) = k.function_map() else {
                continue;
            };
            let user = k.read().expect("read mapping without editing it");
            println!(
                "{}: top row {}, F4 source {:?}, user entries {}",
                k.string("Product").unwrap_or_default(),
                entries.len(),
                entries
                    .iter()
                    .find(|m| m.dst == 0x70000003d)
                    .map(|m| format!("{:#x}", m.src)),
                user.len()
            );
            count += 1;
        }
        assert!(count > 0);
    }
}
