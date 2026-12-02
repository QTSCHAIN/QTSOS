//! Canonical, depth- and item-bounded RLP. No unchecked indexing or recursive unbounded decode.
use crate::{invalid, Result, U256};

#[derive(Clone, Debug)]
pub struct Item<'a> {
    pub raw: &'a [u8],
    kind: Kind<'a>,
}
#[derive(Clone, Debug)]
enum Kind<'a> {
    Bytes(&'a [u8]),
    List(Vec<Item<'a>>),
}

impl<'a> Item<'a> {
    pub fn bytes(&self) -> Result<&'a [u8]> {
        match &self.kind {
            Kind::Bytes(b) => Ok(b),
            _ => Err(invalid("RLP bytes expected")),
        }
    }
    pub fn list(&self) -> Result<&[Item<'a>]> {
        match &self.kind {
            Kind::List(v) => Ok(v),
            _ => Err(invalid("RLP list expected")),
        }
    }
    pub fn is_list(&self) -> bool {
        matches!(self.kind, Kind::List(_))
    }
    pub fn uint(&self) -> Result<U256> {
        let b = self.bytes()?;
        if b.len() > 32 || b.first() == Some(&0) {
            return Err(invalid("noncanonical or oversized RLP integer"));
        }
        Ok(U256::from_be_slice(b))
    }
    pub fn u64(&self) -> Result<u64> {
        self.uint()?
            .try_into()
            .map_err(|_| invalid("integer exceeds u64"))
    }
}

pub fn decode(bytes: &[u8]) -> Result<Item<'_>> {
    let mut remaining = 1_000_000usize;
    let (item, end) = parse(bytes, 0, 0, &mut remaining)?;
    if end != bytes.len() {
        return Err(invalid("trailing bytes after RLP item"));
    }
    Ok(item)
}

fn parse<'a>(
    data: &'a [u8],
    start: usize,
    depth: usize,
    budget: &mut usize,
) -> Result<(Item<'a>, usize)> {
    if depth > 32 || *budget == 0 {
        return Err(invalid("RLP depth/item limit exceeded"));
    }
    *budget -= 1;
    let prefix = *data.get(start).ok_or_else(|| invalid("truncated RLP"))?;
    if prefix < 0x80 {
        return Ok((
            Item {
                raw: &data[start..start + 1],
                kind: Kind::Bytes(&data[start..start + 1]),
            },
            start + 1,
        ));
    }
    let list = prefix >= 0xc0;
    let short_limit = if list { 0xf7 } else { 0xb7 };
    let short_base = if list { 0xc0 } else { 0x80 };
    let (payload, len) = if prefix <= short_limit {
        (start + 1, (prefix - short_base) as usize)
    } else {
        let n = (prefix - short_limit) as usize;
        if n > std::mem::size_of::<usize>() {
            return Err(invalid("RLP length overflow"));
        }
        let end = start
            .checked_add(1 + n)
            .ok_or_else(|| invalid("RLP length overflow"))?;
        let size = data
            .get(start + 1..end)
            .ok_or_else(|| invalid("truncated RLP length"))?;
        if size.first() == Some(&0) {
            return Err(invalid("noncanonical RLP length"));
        }
        let mut len = 0usize;
        for b in size {
            len = len
                .checked_mul(256)
                .and_then(|v| v.checked_add(*b as usize))
                .ok_or_else(|| invalid("RLP length overflow"))?;
        }
        if len < 56 {
            return Err(invalid("noncanonical long RLP"));
        }
        (end, len)
    };
    let end = payload
        .checked_add(len)
        .ok_or_else(|| invalid("RLP length overflow"))?;
    let body = data
        .get(payload..end)
        .ok_or_else(|| invalid("truncated RLP payload"))?;
    let kind = if list {
        let mut items = Vec::new();
        let mut offset = 0;
        while offset < body.len() {
            let (item, next) = parse(body, offset, depth + 1, budget)?;
            items.push(item);
            offset = next;
        }
        Kind::List(items)
    } else {
        if body.len() == 1 && body[0] < 0x80 {
            return Err(invalid("noncanonical single byte RLP"));
        }
        Kind::Bytes(body)
    };
    Ok((
        Item {
            raw: &data[start..end],
            kind,
        },
        end,
    ))
}

pub fn bytes(value: &[u8]) -> Vec<u8> {
    rlp::encode(&value).to_vec()
}
pub fn uint(value: U256) -> Vec<u8> {
    let b = value.to_be_bytes::<32>();
    let first = b.iter().take_while(|b| **b == 0).count();
    bytes(&b[first..])
}
pub fn number(value: u64) -> Vec<u8> {
    uint(U256::from(value))
}
pub fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = rlp::RlpStream::new_list(items.len());
    for item in items {
        out.append_raw(item, 1);
    }
    out.out().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_noncanonical_truncated_and_deep_inputs() {
        for b in [
            &[0x81, 0x01][..],
            &[0xb8, 1, 0x80],
            &[0xb9, 0, 56],
            &[0xc1],
            &[0x80, 0x80],
        ] {
            assert!(decode(b).is_err());
        }
        let mut deep = bytes(b"x");
        for _ in 0..40 {
            deep = list(&[deep]);
        }
        assert!(decode(&deep).is_err());
        assert!(decode(&[0x00]).unwrap().u64().is_err());
    }
    #[test]
    fn integer_roundtrip() {
        for n in [0, 1, 127, 128, 256, u64::MAX] {
            assert_eq!(decode(&number(n)).unwrap().u64().unwrap(), n);
        }
    }
}
