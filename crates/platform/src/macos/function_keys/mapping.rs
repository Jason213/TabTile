//! 键盘驱动的 Fn 表先执行，UserKeyMapping 作用于转换后的用途码。
use super::Mapping;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::OnceLock;

pub(super) type Owned = BTreeMap<u64, Vec<Mapping>>;
pub(super) const TOP_ROW: std::ops::RangeInclusive<u64> = 0x70000003a..=0x700000045;

pub(super) fn function_map(text: &str) -> Option<Vec<Mapping>> {
    // IORegistry 用 16 位页码和 16 位用途码，UserKeyMapping 用两个 32 位字段。
    let values = text
        .trim()
        .trim_end_matches(',')
        .split(',')
        .map(|part| {
            let raw = u32::from_str_radix(part.trim().strip_prefix("0x")?, 16).ok()?;
            Some((u64::from(raw >> 16) << 32) | u64::from(raw & 0xffff))
        })
        .collect::<Option<Vec<_>>>()?;
    let mut result = Vec::new();
    for pair in values.chunks(2) {
        let [key, media] = *pair else { return None };
        if !TOP_ROW.contains(&key) || key == media || media == 0 {
            continue;
        }
        if result
            .iter()
            .any(|m: &Mapping| m.src == media || m.dst == key)
        {
            return None;
        }
        result.push(Mapping {
            src: media,
            dst: key,
        });
    }
    Some(result)
}

/// 同值条目重复时不写回。否则写成后若回读失败，下一次恢复会误删别人的剩余条目。
pub(super) fn remove(current: &[Mapping], owned: &[Mapping]) -> Option<Vec<Mapping>> {
    let mut remaining = current.to_vec();
    for entry in owned {
        if let Some(i) = remaining.iter().position(|m| m == entry) {
            if remaining[i + 1..].contains(entry) {
                return None;
            }
            remaining.remove(i);
        }
    }
    Some(remaining)
}

/// 记录损坏时只检查，不认领映射。若有 F 键目标，必须能排除它来自该键盘的顶行表。
pub(super) fn clear_of_top_row(
    current: Option<&[Mapping]>,
    available: impl FnOnce() -> Option<Vec<Mapping>>,
) -> bool {
    let Some(current) = current else { return false };
    !current.iter().any(|m| TOP_ROW.contains(&m.dst))
        || available().is_some_and(|table| !current.iter().any(|m| table.contains(m)))
}

/// 返回可新增的映射和因冲突跳过的 F 键编号。已有的相同条目无需写入，也不归本程序撤销。
pub(super) fn additions(
    current: &[Mapping],
    available: &[Mapping],
    selected: &[u64],
) -> (Vec<Mapping>, Vec<u8>) {
    let mut add = Vec::new();
    let mut conflicts = Vec::new();
    for m in available.iter().filter(|m| selected.contains(&m.dst)) {
        let keys = [m.src, m.dst];
        if current
            .iter()
            .any(|other| other != m && (keys.contains(&other.src) || keys.contains(&other.dst)))
        {
            conflicts.push((m.dst - TOP_ROW.start() + 1) as u8);
        } else if !current.contains(m) {
            add.push(*m);
        }
    }
    (add, conflicts)
}

/// 写入前发现其他程序改了同一张表时，本次未写入，撤销时不能删除对方的映射。
/// 已经发起写入但结果不明时保留记录，恢复时以当前表为准。
pub(super) fn record_result(owned: &mut Owned, id: u64, result: Option<bool>) -> bool {
    if result.is_none() {
        owned.remove(&id);
    }
    result == Some(true)
}

fn boot() -> io::Result<&'static str> {
    static ID: OnceLock<String> = OnceLock::new();
    if let Some(id) = ID.get() {
        return Ok(id);
    }
    // 只缓存成功结果，临时查询失败不能让后续的恢复一直失效。
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()?;
    let id = std::str::from_utf8(&out.stdout).unwrap_or_default().trim();
    if !out.status.success() || !valid_boot_id(id) {
        return Err(io::Error::other("boot session unavailable"));
    }
    Ok(ID.get_or_init(|| id.to_owned()))
}

pub(super) fn save(path: &Path, owned: &Owned) -> io::Result<()> {
    if owned.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let mut text = format!("{}\n", boot()?);
    for (id, maps) in owned {
        for m in maps {
            text.push_str(&format!("{id} {} {}\n", m.src, m.dst));
        }
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no recovery directory"))?;
    std::fs::create_dir_all(dir)?;
    // 只向自己新建的文件写入，不能跟随同名临时路径上的符号链接。
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 损坏记录不能证明任何条目属于本程序。只有逐键盘确认无残留后才能放行，
/// 不能用部分解析的内容撤销映射。正常启动没有记录时不查询 HID。
pub(super) fn load(path: &Path, cleared: impl FnOnce() -> bool) -> io::Result<Owned> {
    // 恢复记录用于认领系统映射。只读原路径上的普通文件，避免跟随链接或阻塞在管道上。
    let mut file = match std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Owned::new()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("恢复记录不是普通文件"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let boot = boot()?;
    match std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse(text, boot))
    {
        Some(owned) if !owned.is_empty() => return Ok(owned),
        Some(_) => {}
        None if cleared() => log::warn!("function keys: 恢复记录损坏，已确认无残留映射"),
        None => return Err(io::Error::other("无法确认损坏记录对应的映射已撤销")),
    }
    let empty = Owned::new();
    // 仅旧记录或确认无残留的坏记录走到这里。目录只读不应影响 Hyper 启用。
    if let Err(e) = save(path, &empty) {
        log::warn!("function keys: 无法清理已失效的恢复记录 {e}");
    }
    Ok(empty)
}

fn valid_boot_id(session: &str) -> bool {
    session.len() == 36
        && session.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn parse(text: &str, boot: &str) -> Option<Owned> {
    let mut lines = text.lines();
    let mut result = Owned::new();
    let session = lines.next()?;
    // 只有完整的启动 UUID 才能区分旧记录和损坏的首行。
    if !valid_boot_id(session) {
        return None;
    }
    if !session.eq_ignore_ascii_case(boot) {
        return Some(result);
    }
    if !text.ends_with('\n') {
        return None;
    }
    for line in lines {
        let mut fields = line.split_whitespace();
        let id = fields.next()?.parse().ok()?;
        let src = fields.next()?.parse().ok()?;
        let dst = fields.next()?.parse().ok()?;
        if fields.next().is_some() || !TOP_ROW.contains(&dst) || src == 0 || src == dst {
            return None;
        }
        let maps = result.entry(id).or_default();
        if maps.iter().any(|m| m.src == src || m.dst == dst) {
            return None;
        }
        maps.push(Mapping { src, dst });
    }
    (!result.is_empty()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_ownership_never_licenses_removal() {
        let row = Mapping {
            src: 0xc00000221,
            dst: 0x70000003d,
        };
        let other = Mapping {
            src: 0x700000039,
            dst: row.dst,
        };
        assert!(!clear_of_top_row(None, || Some(vec![row])));
        assert!(clear_of_top_row(Some(&[]), || panic!(
            "没有 F 键映射，无需读取顶行表"
        )));
        assert!(!clear_of_top_row(Some(&[row]), || None));
        assert!(!clear_of_top_row(Some(&[other, row]), || Some(vec![row])));
        assert!(clear_of_top_row(Some(&[other]), || Some(vec![row])));
    }

    #[test]
    fn separate_devices_and_restore() {
        let caps = Mapping {
            src: 0x700000039,
            dst: 0x70000006d,
        };
        for (usage, src) in [("0x000c0221", 0x0c00000221), ("0xff010004", 0xff0100000004)] {
            let table = function_map(&format!("0x0007003d,{usage},0x00070040,0x000c00b4")).unwrap();
            let f4 = Mapping {
                src,
                dst: 0x70000003d,
            };
            assert_eq!(table[0], f4);
            assert_eq!(additions(&[caps], &table, &[f4.dst]), (vec![f4], vec![]));
            assert_eq!(additions(&[caps, f4], &table, &[f4.dst]), (vec![], vec![]));
            let other = Mapping {
                src,
                dst: 0x70000006b,
            };
            assert_eq!(
                additions(&[other], &table, &[f4.dst, table[1].dst]),
                (vec![table[1]], vec![4])
            );
            for occupied in [
                Mapping {
                    src: f4.dst,
                    dst: caps.dst,
                },
                Mapping {
                    src: caps.src,
                    dst: f4.dst,
                },
                Mapping {
                    src: caps.src,
                    dst: f4.src,
                },
            ] {
                assert_eq!(additions(&[occupied], &table, &[f4.dst]), (vec![], vec![4]));
            }
            let remaining = remove(&[caps, f4, table[1]], &[f4]).unwrap();
            assert_eq!(remaining, [caps, table[1]]);
            assert_eq!(remove(&remaining, &[f4]).unwrap(), remaining);
            assert_eq!(remove(&[caps, other], &[f4]).unwrap(), [caps, other]);
            assert_eq!(remove(&[caps, f4, other, f4], &[f4]), None);
        }
    }

    #[test]
    fn every_subset_of_the_top_row() {
        let table: Vec<_> = (0..12)
            .map(|i| Mapping {
                src: 0xc00000020 + i,
                dst: 0x70000003a + i,
            })
            .collect();
        for mask in 0_u16..4096 {
            let selected: Vec<_> = table
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, m)| m.dst)
                .collect();
            let (own, conflicts) = additions(&[], &table, &selected);
            assert!(conflicts.is_empty());
            assert_eq!(own.iter().map(|m| m.dst).collect::<Vec<_>>(), selected);
            assert!(remove(&own, &own).unwrap().is_empty());
        }
    }

    #[test]
    fn no_ownership_if_preflight_changed() {
        let pair = Mapping {
            src: 0xc00000221,
            dst: 0x70000003d,
        };
        let mut own = Owned::from([(1, vec![pair]), (2, vec![pair])]);
        assert!(!record_result(&mut own, 1, None));
        assert!(!own.contains_key(&1));
        assert!(!record_result(&mut own, 2, Some(false)));
        assert_eq!(own[&2], vec![pair]);
        assert!(record_result(&mut own, 2, Some(true)));
    }

    #[test]
    fn recovery_file_roundtrip_and_failure() {
        let root = std::env::temp_dir().join(format!("tabtile-fn-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("function-keys.recovery");
        assert!(load(&root, || false).is_err());
        let rows = Owned::from([(
            1,
            vec![Mapping {
                src: 0xc00000221,
                dst: 0x70000003d,
            }],
        )]);
        let read = || load(&file, || panic!("有效或不存在的记录不查询键盘"));
        assert!(read().unwrap().is_empty());
        let other = root.join("other");
        std::fs::write(&other, b"untouched").unwrap();
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&other, &tmp).unwrap();
        assert_eq!(
            save(&file, &rows).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&other).unwrap(), b"untouched");
        std::fs::remove_file(tmp).unwrap();
        std::fs::remove_file(&other).unwrap();
        save(&file, &rows).unwrap();
        assert_eq!(read().unwrap(), rows);
        std::os::unix::fs::symlink(&file, &other).unwrap();
        let linked = load(&other, || false);
        std::fs::remove_file(&other).unwrap();
        assert!(save(&file.join("bad"), &rows).is_err());
        assert_eq!(read().unwrap(), rows);
        save(&file, &Owned::new()).unwrap();
        assert!(!file.exists());
        let invalid = format!("{}\n1 51539608097 30064771133\nbad\n", boot().unwrap());
        for bytes in [b"".as_slice(), b"broken\n", b"\xff", invalid.as_bytes()] {
            std::fs::write(&file, bytes).unwrap();
            assert!(load(&file, || false).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
            assert!(load(&file, || true).unwrap().is_empty());
            assert!(!file.exists());
        }
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = std::fs::metadata(&root).unwrap();
        if dir.uid() != 0 {
            std::fs::write(&file, b"").unwrap();
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
            let clean = load(&file, || true);
            let write = save(&file, &rows);
            std::fs::set_permissions(&root, dir.permissions()).unwrap();
            assert!(clean.unwrap().is_empty());
            assert!(write.is_err());
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
        assert!(linked.is_err(), "不能从链接指向的文件认领键盘映射");
    }

    #[test]
    fn malformed_map_or_stale_journal() {
        assert!(function_map("0x0007003d").is_none());
        assert!(function_map("0x7003d,0xc0221,0x70040,0xc0221").is_none());
        let boot = "870B6332-2683-4469-AFB0-6DC1330085AA";
        let old = "975D369C-0002-41A7-B1AD-33425F110BA1";
        assert!(parse(&format!("{boot}\n1 2 3\n"), boot).is_none());
        assert!(parse(&format!("{old}\n1 2 3\n"), boot).unwrap().is_empty());
        assert!(parse(&format!("{boot}\n"), boot).is_none());
        assert!(parse(&format!("{boot}\n1 2 30064771133"), boot).is_none());
        assert_eq!(
            parse(&format!("{boot}\n10 51539608097 30064771133\n"), boot).unwrap()[&10][0].dst,
            0x70000003d
        );
    }
}
