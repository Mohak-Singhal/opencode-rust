//! Decode object IDs from supported Git pack index files.

/// Object IDs from a version 2 pack index; `None` for version 1 indexes and for packs with
/// 64-bit offsets, whose hash length this size check cannot derive.
pub fn pack_index_object_ids(bytes: &[u8]) -> Option<Vec<String>> {
    let u32_at = |offset: usize| {
        u32::from_be_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("slice is exactly 4 bytes"),
        )
    };
    if bytes.len() < 1032 || u32_at(0) != 0xff74_4f63 || u32_at(4) != 2 {
        return None;
    }
    let count = u32_at(8 + 255 * 4) as i64;
    let numerator = bytes.len() as i64 - 1032 - 8 * count;
    if numerator < 0 || numerator % (count + 2) != 0 {
        return None;
    }
    let hash = (numerator / (count + 2)) as usize;
    if hash != 20 && hash != 32 {
        return None;
    }
    Some(
        (0..count as usize)
            .map(|index| {
                let start = 1032 + index * hash;
                bytes[start..start + hash]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect()
            })
            .collect(),
    )
}
