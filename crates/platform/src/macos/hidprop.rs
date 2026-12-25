//! 读写系统的键位映射表：全局表，以及每个输入设备服务自己的表。`hidutil` 命令不能指定某一个服务
//! （同型号的两个键盘各项属性都相同），所以直接用 IOKit 的接口。

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type};

use super::hidmap::{Mapping, Service, Tables, Writes};

const KEY: &str = "UserKeyMapping";
const SRC: &str = "HIDKeyboardModifierMappingSrc";
const DST: &str = "HIDKeyboardModifierMappingDst";

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventSystemClientCreateSimpleClient(allocator: *const c_void) -> *mut CFType;
    fn IOHIDEventSystemClientCopyServices(client: &CFType) -> *mut CFArray;
    fn IOHIDEventSystemClientCopyProperty(client: &CFType, key: &CFString) -> *mut CFType;
    fn IOHIDEventSystemClientSetProperty(client: &CFType, key: &CFString, value: &CFArray) -> u8;
    fn IOHIDServiceClientConformsTo(service: &CFType, usage_page: u32, usage: u32) -> i32;
    fn IOHIDServiceClientGetRegistryID(service: &CFType) -> *mut CFType;
    fn IOHIDServiceClientCopyProperty(service: &CFType, key: &CFString) -> *mut CFType;
    fn IOHIDServiceClientSetProperty(service: &CFType, key: &CFString, value: &CFArray) -> u8;
}

/// 接管系统接口按“创建 / 复制”规则返回的引用；空指针为 `None`。
fn owned<T: Type>(p: *mut T) -> Option<CFRetained<T>> {
    // SAFETY: 调用方只传入上面几个 Create / Copy 函数的返回值，引用归调用方。
    NonNull::new(p).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// 功能键复用连接，每次切换应用时重新枚举服务，不能缓存已拔出的设备。
pub(super) struct HidClient(CFRetained<CFType>);

pub(super) struct HidService {
    pub(super) id: u64,
    handle: CFRetained<CFType>,
}

impl HidClient {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: 空的分配器表示用默认的。
        owned(unsafe { IOHIDEventSystemClientCreateSimpleClient(std::ptr::null()) }).map(Self)
    }

    fn services(&self) -> Option<CFRetained<CFArray<CFType>>> {
        // SAFETY: 连接有效，Copy 返回的数组持有各个服务对象。
        unsafe {
            let list = owned(IOHIDEventSystemClientCopyServices(&self.0))?;
            Some(CFRetained::cast_unchecked(list))
        }
    }

    /// 恢复功能键时不能漏掉身份不明的键盘，否则可能把它误判为已断开。
    pub(super) fn keyboards(&self) -> Option<Vec<HidService>> {
        self.services()?
            .iter()
            .filter(|s| is_keyboard(s))
            .map(|handle| {
                let id = u64::try_from(registry_id(&handle)?).ok()?;
                Some(HidService { id, handle })
            })
            .collect()
    }
}

fn is_keyboard(service: &CFType) -> bool {
    // SAFETY: 服务来自 CopyServices。用途页 1（通用桌面）、用途 6（键盘）。
    unsafe { IOHIDServiceClientConformsTo(service, 1, 6) != 0 }
}

fn registry_id(service: &CFType) -> Option<i64> {
    // SAFETY: service 有效；返回的引用归服务所有，读完即不再使用。
    let id = unsafe { IOHIDServiceClientGetRegistryID(service).as_ref() }?;
    id.downcast_ref::<CFNumber>()?.as_i64()
}

impl HidService {
    fn property(&self, key: &'static str) -> Option<CFRetained<CFType>> {
        // SAFETY: 服务在调用期间存活，Copy 返回值归调用者。
        owned(unsafe {
            IOHIDServiceClientCopyProperty(&self.handle, &CFString::from_static_str(key))
        })
    }

    pub(super) fn string(&self, key: &'static str) -> Option<String> {
        Some(self.property(key)?.downcast_ref::<CFString>()?.to_string())
    }

    /// 功能键要原样保留其他工具的条目。空属性只有在服务仍在线时才视为空表。
    pub(super) fn read(&self) -> Option<Vec<Mapping>> {
        match self.property(KEY) {
            Some(value) => table(&value, ReadMode::Strict),
            None => self.string("Product").map(|_| Vec::new()),
        }
    }

    /// 仅写当前服务。返回值表示系统调用结果，功能键还需回读确认。
    pub(super) fn write(&self, value: &CFArray) -> bool {
        // SAFETY: 服务、键名和不可变映射数组均在调用期间有效。
        unsafe {
            IOHIDServiceClientSetProperty(&self.handle, &CFString::from_static_str(KEY), value) != 0
        }
    }
}

/// Hyper Key 读取全局表和各服务的快照，用同一批服务写回。
pub(super) struct HidSystem {
    client: HidClient,
    services: Vec<HidService>,
}

impl HidSystem {
    /// 打开连接并列出服务；失败时为 `None`。
    pub(super) fn open() -> Option<HidSystem> {
        let client = HidClient::new();
        let list = client.as_ref().and_then(HidClient::services);
        let (Some(client), Some(list)) = (client, list) else {
            log::error!("hyper: 打不开输入事件系统，读写不了键位映射");
            return None;
        };
        let services = list
            .iter()
            .filter_map(|handle| {
                let id = registry_id(&handle)? as u64;
                Some(HidService { id, handle })
            })
            .collect();
        Some(HidSystem { client, services })
    }

    /// 现有的映射表。
    pub(super) fn tables(&self) -> Tables {
        let key = CFString::from_static_str(KEY);
        // SAFETY: client 在 self 存续期间有效，Copy 返回值归调用者。
        let global = owned(unsafe { IOHIDEventSystemClientCopyProperty(&self.client.0, &key) });
        Tables {
            global: global
                .and_then(|v| table(&v, ReadMode::SkipInvalid))
                .unwrap_or_default(),
            services: self
                .services
                .iter()
                .map(|s| Service {
                    id: s.id,
                    keyboard: is_keyboard(&s.handle),
                    table: s
                        .property(KEY)
                        .and_then(|v| table(&v, ReadMode::SkipInvalid)),
                })
                .collect(),
        }
    }

    /// 按 `w` 写入，返回全局表是否写成。单个服务写不进去只记日志：它可能刚被拔掉。
    pub(super) fn write(&self, w: &Writes) -> bool {
        let key = CFString::from_static_str(KEY);
        // SAFETY: 同 `tables`。
        if let Some(global) = &w.global
            && unsafe { IOHIDEventSystemClientSetProperty(&self.client.0, &key, &array(global)) }
                == 0
        {
            log::error!("hyper: 写入键位映射失败");
            return false;
        }
        for (id, list) in &w.services {
            let found = self.services.iter().find(|s| s.id == *id);
            if !found.is_some_and(|s| s.write(&array(list))) {
                log::warn!("hyper: 写入服务 {id:#x} 的键位映射失败");
            }
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    SkipInvalid,
    Strict,
}

/// Hyper 沿用跳过无效条目的行为。功能键拒绝无法无损写回的整张表。
fn table(value: &CFType, mode: ReadMode) -> Option<Vec<Mapping>> {
    // SAFETY: 该属性的数组元素都是 CFType。
    let list: &CFArray<CFType> = unsafe { value.downcast_ref::<CFArray>()?.cast_unchecked() };
    let (src, dst) = (
        CFString::from_static_str(SRC),
        CFString::from_static_str(DST),
    );
    let entry = |item: CFRetained<CFType>| {
        let d = item.downcast_ref::<CFDictionary>()?;
        // SAFETY: 属性列表的键值都是 CF 对象，读取前检查数值类型。
        let d: &CFDictionary<CFType, CFType> = unsafe { d.cast_unchecked() };
        if mode == ReadMode::Strict && d.len() != 2 {
            return None;
        }
        let field = |k: &CFType| {
            let n = d.get(k)?.downcast_ref::<CFNumber>()?.as_i64()?;
            match mode {
                ReadMode::Strict => u64::try_from(n).ok(),
                ReadMode::SkipInvalid => Some(n as u64),
            }
        };
        Some(Mapping {
            src: field(&src)?,
            dst: field(&dst)?,
        })
    };
    match mode {
        ReadMode::SkipInvalid => Some(list.iter().filter_map(entry).collect()),
        ReadMode::Strict => list.iter().map(entry).collect(),
    }
}

/// 映射条目对应的属性值。
pub(super) fn array(list: &[Mapping]) -> CFRetained<CFArray> {
    let (src, dst) = (
        CFString::from_static_str(SRC),
        CFString::from_static_str(DST),
    );
    let items: Vec<_> = list
        .iter()
        .map(|m| {
            let (s, d) = (
                CFNumber::new_i64(m.src as i64),
                CFNumber::new_i64(m.dst as i64),
            );
            CFDictionary::from_slices(&[&*src, &*dst], &[&*s, &*d])
        })
        .collect();
    let array = CFArray::from_retained_objects(&items);
    // SAFETY: 只是去掉元素类型。
    unsafe { CFRetained::cast_unchecked(array) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两种读取方式对完整映射表和空表的结果一致。
    #[test]
    fn mapping_values_round_trip() {
        let list = [
            Mapping {
                src: 0x7000000E6,
                dst: 0x70000006F,
            },
            Mapping {
                src: 0xFF0000000003,
                dst: 0x700000039,
            },
        ];
        for mode in [ReadMode::SkipInvalid, ReadMode::Strict] {
            assert_eq!(table(&array(&list), mode), Some(list.to_vec()));
            assert_eq!(table(&array(&[]), mode), Some(vec![]));
            assert_eq!(table(&CFNumber::new_i64(1), mode), None);
        }
    }

    #[test]
    fn strict_read_rejects_partial_or_lossy_tables() {
        let src = CFString::from_static_str(SRC);
        let dst = CFString::from_static_str(DST);
        let extra = CFString::from_static_str("Extra");
        let a = CFNumber::new_i64(1);
        let b = CFNumber::new_i64(2);
        let valid = CFDictionary::from_slices(&[&*src, &*dst], &[&*a, &*b]);
        let partial = CFDictionary::from_slices(&[&*src], &[&*a]);
        let extended = CFDictionary::from_slices(&[&*src, &*dst, &*extra], &[&*a, &*b, &*a]);
        let negative = CFDictionary::from_slices(&[&*src, &*dst], &[&*a, &*CFNumber::new_i64(-1)]);
        let m = Mapping { src: 1, dst: 2 };
        let wrapped = Mapping {
            src: 1,
            dst: u64::MAX,
        };
        for (item, expected) in [
            (partial, vec![m]),
            (extended, vec![m, m]),
            (negative, vec![m, wrapped]),
        ] {
            let value = CFArray::from_retained_objects(&[valid.clone(), item]);
            assert_eq!(table(&value, ReadMode::Strict), None);
            assert_eq!(table(&value, ReadMode::SkipInvalid), Some(expected));
        }
        let wrong_type = CFDictionary::from_slices(&[&*src, &*dst], &[&*src, &*dst]);
        let value = CFArray::from_retained_objects(&[wrong_type]);
        assert_eq!(table(&value, ReadMode::Strict), None);
        assert_eq!(table(&value, ReadMode::SkipInvalid), Some(vec![]));
    }
}
