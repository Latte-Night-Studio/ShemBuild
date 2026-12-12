use anyhow::{Context, Result, bail};

const MAX_ITEMS: usize = 2_000_000;
const MAX_DEPTH: usize = 64;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum Nbt {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(String),
    List(Vec<Nbt>),
    Compound(std::collections::HashMap<String, Nbt>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Nbt {
    pub fn as_compound(&self) -> Option<&std::collections::HashMap<String, Nbt>> {
        match self {
            Nbt::Compound(value) => Some(value),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn get(&self, name: &str) -> Option<&Nbt> {
        self.as_compound()?.get(name)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Nbt::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Nbt::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i16(&self) -> Option<i16> {
        match self {
            Nbt::Short(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_byte_array(&self) -> Option<&[u8]> {
        match self {
            Nbt::ByteArray(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_int_array(&self) -> Option<&[i32]> {
        match self {
            Nbt::IntArray(value) => Some(value),
            _ => None,
        }
    }
}

pub fn read_root(data: &[u8]) -> Result<(String, Nbt)> {
    let mut reader = Reader {
        data,
        position: 0,
        items: 0,
    };
    if reader.read_u8()? != 10 {
        bail!("File does not start with a root NBT compound.");
    }
    let root_name = reader.read_string()?;
    let root = reader.read_payload(10, 0)?;
    if reader.position != data.len() {
        bail!("Extra data follows the root NBT compound.");
    }
    Ok((root_name, root))
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
    items: usize,
}

impl<'a> Reader<'a> {
    fn add_items(&mut self, count: usize) -> Result<()> {
        self.items = self
            .items
            .checked_add(count)
            .context("NBT item count overflow")?;
        if self.items > MAX_ITEMS {
            bail!("NBT structure exceeds the {MAX_ITEMS} item prototype limit.");
        }
        Ok(())
    }

    fn ensure(&self, count: usize) -> Result<()> {
        if count > self.data.len().saturating_sub(self.position) {
            bail!("NBT payload is truncated.");
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        self.ensure(1)?;
        let value = self.data[self.position];
        self.position += 1;
        Ok(value)
    }

    fn read_bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        self.ensure(count)?;
        let start = self.position;
        self.position += count;
        Ok(&self.data[start..self.position])
    }

    fn read_i16(&mut self) -> Result<i16> {
        let bytes = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn read_i32(&mut self) -> Result<i32> {
        let bytes = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i64(&mut self) -> Result<i64> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_length(&mut self) -> Result<usize> {
        let value = self.read_i32()?;
        if value < 0 {
            bail!("NBT contains a negative list or array length.");
        }
        Ok(value as usize)
    }

    fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes(2)?;
        let length = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
        let data = self.read_bytes(length)?;
        Ok(std::str::from_utf8(data)
            .context("NBT string is not valid UTF-8")?
            .to_owned())
    }

    fn read_payload(&mut self, tag_type: u8, depth: usize) -> Result<Nbt> {
        if depth > MAX_DEPTH {
            bail!("NBT structure is too deep for the prototype.");
        }
        self.add_items(1)?;
        match tag_type {
            1 => Ok(Nbt::Byte(self.read_u8()? as i8)),
            2 => Ok(Nbt::Short(self.read_i16()?)),
            3 => Ok(Nbt::Int(self.read_i32()?)),
            4 => Ok(Nbt::Long(self.read_i64()?)),
            5 => {
                let value = self.read_i32()?;
                Ok(Nbt::Float(f32::from_bits(value as u32)))
            }
            6 => {
                let value = self.read_i64()?;
                Ok(Nbt::Double(f64::from_bits(value as u64)))
            }
            7 => {
                let count = self.read_length()?;
                self.ensure(count)?;
                Ok(Nbt::ByteArray(self.read_bytes(count)?.to_vec()))
            }
            8 => Ok(Nbt::String(self.read_string()?)),
            9 => self.read_list(depth),
            10 => self.read_compound(depth),
            11 => {
                let count = self.read_length()?;
                self.ensure(count.saturating_mul(4))?;
                self.add_items(count)?;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(self.read_i32()?);
                }
                Ok(Nbt::IntArray(values))
            }
            12 => {
                let count = self.read_length()?;
                self.ensure(count.saturating_mul(8))?;
                self.add_items(count)?;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(self.read_i64()?);
                }
                Ok(Nbt::LongArray(values))
            }
            other => bail!("Unknown NBT tag type {other}."),
        }
    }

    fn read_compound(&mut self, depth: usize) -> Result<Nbt> {
        let mut values = std::collections::HashMap::new();
        loop {
            let tag_type = self.read_u8()?;
            if tag_type == 0 {
                return Ok(Nbt::Compound(values));
            }
            if tag_type > 12 {
                bail!("Unknown NBT tag type {tag_type}.");
            }
            let name = self.read_string()?;
            let value = self.read_payload(tag_type, depth + 1)?;
            if values.insert(name.clone(), value).is_some() {
                bail!("NBT compound contains duplicate field '{name}'.");
            }
        }
    }

    fn read_list(&mut self, depth: usize) -> Result<Nbt> {
        let element_type = self.read_u8()?;
        let count = self.read_length()?;
        if element_type == 0 && count != 0 {
            bail!("NBT list has an invalid element type.");
        }
        if element_type > 12 {
            bail!("NBT list has unknown element type {element_type}.");
        }
        self.add_items(count)?;
        let mut values = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            values.push(self.read_payload(element_type, depth + 1)?);
        }
        Ok(Nbt::List(values))
    }
}
