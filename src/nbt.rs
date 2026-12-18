use anyhow::{Context, Result, bail};

const MAX_ITEMS: usize = 2_000_000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Big,
    Little,
}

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

    pub fn as_list(&self) -> Option<&[Nbt]> {
        match self {
            Nbt::List(value) => Some(value),
            _ => None,
        }
    }
}

pub fn read_root(bytes: &[u8]) -> Result<(String, Nbt)> {
    read_root_with_endian(bytes, Endian::Big)
}

pub fn read_root_le(bytes: &[u8]) -> Result<(String, Nbt)> {
    read_root_with_endian(bytes, Endian::Little)
}

pub fn read_payload_le(bytes: &[u8], tag_type: u8) -> Result<Nbt> {
    let mut reader = Reader {
        bytes,
        offset: 0,
        items: 0,
        endian: Endian::Little,
    };
    let value = reader.read_payload(tag_type, 0)?;
    if reader.offset != reader.bytes.len() {
        bail!("Після NBT-значення знайдено зайві дані.");
    }
    Ok(value)
}

fn read_root_with_endian(bytes: &[u8], endian: Endian) -> Result<(String, Nbt)> {
    let mut reader = Reader {
        bytes,
        offset: 0,
        items: 0,
        endian,
    };
    let root_type = reader.read_u8()?;
    if root_type != 10 {
        bail!("Файл не починається з кореневого NBT-компаунду.");
    }
    let root_name = reader.read_string()?;
    let value = reader.read_payload(10, 0)?;
    if reader.offset != reader.bytes.len() {
        bail!("Після кореневого NBT-компаунду знайдено зайві дані.");
    }
    Ok((root_name, value))
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    items: usize,
    endian: Endian,
}

impl<'a> Reader<'a> {
    fn read_payload(&mut self, tag_type: u8, depth: usize) -> Result<Nbt> {
        if depth > MAX_DEPTH {
            bail!("Структура NBT надто глибока для прототипу.");
        }
        self.add_items(1)?;
        Ok(match tag_type {
            1 => Nbt::Byte(self.read_u8()? as i8),
            2 => Nbt::Short(self.read_i16()?),
            3 => Nbt::Int(self.read_i32()?),
            4 => Nbt::Long(self.read_i64()?),
            5 => Nbt::Float(f32::from_bits(self.read_i32()? as u32)),
            6 => Nbt::Double(f64::from_bits(self.read_i64()? as u64)),
            7 => Nbt::ByteArray(self.read_byte_array()?),
            8 => Nbt::String(self.read_string()?),
            9 => Nbt::List(self.read_list(depth)?),
            10 => Nbt::Compound(self.read_compound(depth)?),
            11 => Nbt::IntArray(self.read_int_array()?),
            12 => Nbt::LongArray(self.read_long_array()?),
            _ => bail!("Файл містить невідомий тип NBT-тега {tag_type}."),
        })
    }

    fn read_compound(&mut self, depth: usize) -> Result<std::collections::HashMap<String, Nbt>> {
        let mut result = std::collections::HashMap::new();
        loop {
            let tag_type = self.read_u8()?;
            if tag_type == 0 {
                return Ok(result);
            }
            if tag_type > 12 {
                bail!("Файл містить невідомий тип NBT-тега {tag_type}.");
            }
            let name = self.read_string()?;
            let value = self.read_payload(tag_type, depth + 1)?;
            if result.insert(name, value).is_some() {
                bail!("NBT-компаунд містить повторені назви полів.");
            }
        }
    }

    fn read_list(&mut self, depth: usize) -> Result<Vec<Nbt>> {
        let element_type = self.read_u8()?;
        let count = self.read_length()?;
        if element_type == 0 && count != 0 {
            bail!("Список NBT містить некоректний тип елемента.");
        }
        let mut result = Vec::with_capacity(count);
        for _ in 0..count {
            result.push(self.read_payload(element_type, depth + 1)?);
        }
        Ok(result)
    }

    fn read_byte_array(&mut self) -> Result<Vec<u8>> {
        let count = self.read_length()?;
        Ok(self.read_slice(count)?.to_vec())
    }

    fn read_int_array(&mut self) -> Result<Vec<i32>> {
        let count = self.read_length()?;
        self.ensure_available(count.checked_mul(4).context("Розміри схеми завеликі або некоректні.")?)?;
        self.add_items(1)?;
        let mut result = Vec::with_capacity(count);
        for _ in 0..count {
            result.push(self.read_i32()?);
        }
        Ok(result)
    }

    fn read_long_array(&mut self) -> Result<Vec<i64>> {
        let count = self.read_length()?;
        self.ensure_available(count.checked_mul(8).context("Розміри схеми завеликі або некоректні.")?)?;
        self.add_items(1)?;
        let mut result = Vec::with_capacity(count);
        for _ in 0..count {
            result.push(self.read_i64()?);
        }
        Ok(result)
    }

    fn read_length(&mut self) -> Result<usize> {
        let count = self.read_i32()?;
        if count < 0 {
            bail!("Файл містить від’ємну довжину NBT-списку або масиву.");
        }
        Ok(count as usize)
    }

    fn read_string(&mut self) -> Result<String> {
        let length = self.read_u16()? as usize;
        let bytes = self.read_slice(length)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_slice(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        let bytes = self.read_slice(2)?;
        let array = [bytes[0], bytes[1]];
        Ok(match self.endian {
            Endian::Big => u16::from_be_bytes(array),
            Endian::Little => u16::from_le_bytes(array),
        })
    }

    fn read_i16(&mut self) -> Result<i16> {
        let bytes = self.read_slice(2)?;
        let array = [bytes[0], bytes[1]];
        Ok(match self.endian {
            Endian::Big => i16::from_be_bytes(array),
            Endian::Little => i16::from_le_bytes(array),
        })
    }

    fn read_i32(&mut self) -> Result<i32> {
        let bytes = self.read_slice(4)?;
        let array = [bytes[0], bytes[1], bytes[2], bytes[3]];
        Ok(match self.endian {
            Endian::Big => i32::from_be_bytes(array),
            Endian::Little => i32::from_le_bytes(array),
        })
    }

    fn read_i64(&mut self) -> Result<i64> {
        let bytes = self.read_slice(8)?;
        let array = [
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ];
        Ok(match self.endian {
            Endian::Big => i64::from_be_bytes(array),
            Endian::Little => i64::from_le_bytes(array),
        })
    }

    fn read_slice(&mut self, count: usize) -> Result<&'a [u8]> {
        self.ensure_available(count)?;
        let start = self.offset;
        self.offset += count;
        Ok(&self.bytes[start..self.offset])
    }

    fn ensure_available(&self, count: usize) -> Result<()> {
        if count > self.bytes.len().saturating_sub(self.offset) {
            bail!("Файл обірваний або його структура NBT пошкоджена. Перевірте файл або виберіть інший.");
        }
        Ok(())
    }

    fn add_items(&mut self, count: usize) -> Result<()> {
        self.items = self.items.saturating_add(count);
        if self.items > MAX_ITEMS {
            bail!("Структура NBT перевищує прототипний ліміт {MAX_ITEMS} елементів.");
        }
        Ok(())
    }
}
