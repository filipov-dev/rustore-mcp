//! Разбор ACL файла секрета: атрибут Linux `system.posix_acl_access`.
//!
//! Формат (little-endian): версия `u32`, затем записи по 8 байт — тег `u16`, права `u16`,
//! идентификатор `u32`. При любой неясности ACL не разрешает ничего.

/// Предел размера атрибута. Обычный ACL занимает десятки байт.
pub const MAX_BYTES: usize = 4096;

const VERSION: u32 = 2;

const USER_OBJ: u16 = 0x01;
const USER: u16 = 0x02;
const GROUP_OBJ: u16 = 0x04;
const GROUP: u16 = 0x08;
const MASK: u16 = 0x10;
const OTHER: u16 = 0x20;

/// Все права: чтение, запись и выполнение.
const RWX: u16 = 0o7;

/// Запись ACL: тег, права и идентификатор (он важен только для [`USER`] и [`GROUP`]).
type Entry = (u16, u16, u32);

/// Открывает ли ACL файл только пользователю `uid`, не считая владельца файла.
pub fn allows_only(acl: &[u8], uid: u32) -> bool {
    let Some(entries) = parse(acl) else {
        return false;
    };
    // Обязательные записи. Без маски биты группы в правах файла — права группы-владельца,
    // поэтому маска нужна всегда.
    let has = |tag| entries.iter().any(|entry| entry.0 == tag);
    let mask = entries.iter().find(|entry| entry.0 == MASK);
    let (true, true, true, Some(&(_, mask, _))) = (has(USER_OBJ), has(GROUP_OBJ), has(OTHER), mask)
    else {
        return false;
    };
    entries.iter().all(|&(tag, perm, id)| match tag {
        USER_OBJ | MASK => true,
        USER => id == uid || perm & mask == 0,
        GROUP_OBJ | GROUP => perm & mask == 0,
        // На остальных (`OTHER`) маска не действует.
        _ => perm == 0,
    })
}

/// Записи ACL; `None` — неверная длина или версия, неизвестный тег, лишние права или повтор.
fn parse(acl: &[u8]) -> Option<Vec<Entry>> {
    if acl.len() > MAX_BYTES {
        return None;
    }
    let (version, rest) = acl.split_first_chunk::<4>()?;
    let (chunks, tail) = rest.as_chunks::<8>();
    if u32::from_le_bytes(*version) != VERSION || !tail.is_empty() {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(chunks.len());
    for &[t0, t1, p0, p1, i0, i1, i2, i3] in chunks {
        let tag = u16::from_le_bytes([t0, t1]);
        let perm = u16::from_le_bytes([p0, p1]);
        let id = u32::from_le_bytes([i0, i1, i2, i3]);
        let named = matches!(tag, USER | GROUP);
        if !(named || matches!(tag, USER_OBJ | GROUP_OBJ | MASK | OTHER)) || perm & !RWX != 0 {
            return None;
        }
        // Названные пользователи и группы не повторяются, остальные записи — по одной.
        let repeated = |entry: &Entry| entry.0 == tag && (!named || entry.2 == id);
        if entries.iter().any(repeated) {
            return None;
        }
        entries.push((tag, perm, id));
    }
    Some(entries)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const UID: u32 = 1000;
    const R: u16 = 0o4;

    /// Идентификатор записей без имени (`ACL_UNDEFINED_ID`).
    const NO_ID: u32 = u32::MAX;

    fn encode(entries: &[Entry]) -> Vec<u8> {
        let mut acl = VERSION.to_le_bytes().to_vec();
        for (tag, perm, id) in entries {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        acl
    }

    /// Записи ACL, который создаёт systemd для `LoadCredential=`.
    fn systemd_entries(uid: u32) -> Vec<Entry> {
        vec![
            (USER_OBJ, R, NO_ID),
            (USER, R, uid),
            (GROUP_OBJ, 0, NO_ID),
            (MASK, R, NO_ID),
            (OTHER, 0, NO_ID),
        ]
    }

    /// ACL, который создаёт systemd для `LoadCredential=`.
    pub fn systemd_acl(uid: u32) -> Vec<u8> {
        encode(&systemd_entries(uid))
    }

    /// ACL systemd с заменой записи `index` на `entry`.
    fn changed(index: usize, entry: Entry) -> Vec<u8> {
        let mut entries = systemd_entries(UID);
        entries[index] = entry;
        encode(&entries)
    }

    /// ACL systemd с дополнительными записями.
    fn with(extra: &[Entry]) -> Vec<u8> {
        encode(&[&systemd_entries(UID)[..], extra].concat())
    }

    fn without(tag: u16) -> Vec<u8> {
        let mut entries = systemd_entries(UID);
        entries.retain(|entry| entry.0 != tag);
        encode(&entries)
    }

    #[test]
    fn accepts_access_only_for_the_user() {
        assert_eq!(systemd_acl(UID).len(), 44);
        for (name, acl) in [
            ("systemd", systemd_acl(UID)),
            ("owner can write", changed(0, (USER_OBJ, 0o6, NO_ID))),
            ("user can write", changed(1, (USER, 0o6, UID))),
            // Доступ, который полностью снимает маска, не действует.
            ("masked group", changed(2, (GROUP_OBJ, 0o3, NO_ID))),
            ("masked user", with(&[(USER, 0o2, 1001)])),
            ("masked named group", with(&[(GROUP, 0o3, UID)])),
            (
                "users without access",
                with(&[(USER, 0, 0), (USER, 0, 1001)]),
            ),
        ] {
            assert!(allows_only(&acl, UID), "{name}");
        }
    }

    #[test]
    fn rejects_access_for_others() {
        for (name, acl) in [
            ("another user", systemd_acl(UID + 1)),
            ("root by name", systemd_acl(0)),
            ("second user", with(&[(USER, R, 1001)])),
            ("second user, execute only", {
                let mut entries = systemd_entries(UID);
                entries[3].1 = RWX;
                entries.push((USER, 0o1, 1001));
                encode(&entries)
            }),
            ("unmapped user", with(&[(USER, R, NO_ID)])),
            ("owning group", changed(2, (GROUP_OBJ, R, NO_ID))),
            ("named group", with(&[(GROUP, R, 0)])),
            // Идентификатор группы не путается с идентификатором пользователя.
            ("group with the same id", with(&[(GROUP, R, UID)])),
            ("others", changed(4, (OTHER, R, NO_ID))),
            // Маска не действует на остальных.
            ("others beyond the mask", changed(4, (OTHER, 0o2, NO_ID))),
        ] {
            assert!(!allows_only(&acl, UID), "{name}");
        }
    }

    #[test]
    fn rejects_unclear_acls() {
        let good = systemd_acl(UID);
        for len in 0..good.len() {
            assert!(!allows_only(&good[..len], UID), "{len} bytes");
        }
        let mut version = good.clone();
        version[0] = 1;
        let mut big_endian = good.clone();
        big_endian[..4].copy_from_slice(&VERSION.to_be_bytes());
        for (name, acl) in [
            ("extra byte", [&good[..], &[0]].concat()),
            ("extra bytes", [&good[..], &[0; 8]].concat()),
            ("version 1", version),
            ("big-endian version", big_endian),
            ("no owner", without(USER_OBJ)),
            ("no owning group", without(GROUP_OBJ)),
            ("no mask", without(MASK)),
            ("no others", without(OTHER)),
            (
                "no mask and no names",
                encode(&[(USER_OBJ, R, 0), (GROUP_OBJ, 0, 0), (OTHER, 0, 0)]),
            ),
            ("no tag", with(&[(0, 0, 0)])),
            ("unknown tag", with(&[(0x40, 0, 0)])),
            ("two tags in one", with(&[(USER | GROUP, 0, 0)])),
            ("perm beyond rwx", changed(1, (USER, 0o14, UID))),
            ("mask beyond rwx", changed(3, (MASK, 0o14, NO_ID))),
            ("repeated owner", with(&[(USER_OBJ, R, NO_ID)])),
            ("repeated owner, other id", with(&[(USER_OBJ, R, 0)])),
            ("repeated owning group", with(&[(GROUP_OBJ, 0, NO_ID)])),
            ("repeated mask", with(&[(MASK, 0, NO_ID)])),
            ("repeated others", with(&[(OTHER, 0, NO_ID)])),
            ("repeated user", with(&[(USER, R, UID)])),
            ("repeated group", with(&[(GROUP, 0, 5), (GROUP, 0, 5)])),
            ("too long", {
                let users: Vec<Entry> = (2000..2600).map(|id| (USER, 0, id)).collect();
                with(&users)
            }),
        ] {
            assert!(!allows_only(&acl, UID), "{name}");
        }
    }
}
