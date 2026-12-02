use crate::{DataType, Value};
use anyhow::{Result, ensure};

#[derive(Clone, Copy)]
pub enum ByteOrder {
    BigEndian,
    LittleEndian,
}

impl DataType {
    /// Width of fixed-size scalar encodings in bytes. Protocol bit areas may store Bool in a single bit.
    pub fn scalar_width(self) -> Option<usize> {
        match self {
            Self::Bool => Some(1),
            Self::Int16 | Self::UInt16 => Some(2),
            Self::Int32 | Self::UInt32 | Self::Float => Some(4),
            Self::Int64 | Self::UInt64 | Self::Double => Some(8),
            Self::String | Self::ByteArray => None,
        }
    }
}

impl Value {
    pub fn decode_scalar(kind: DataType, bytes: &[u8], order: ByteOrder) -> Result<Self> {
        ensure!(
            kind.scalar_width() == Some(bytes.len()),
            "数据长度与类型不匹配"
        );
        let mut wide = [0; 8];
        let bits = match order {
            ByteOrder::BigEndian => {
                wide[8 - bytes.len()..].copy_from_slice(bytes);
                u64::from_be_bytes(wide)
            }
            ByteOrder::LittleEndian => {
                wide[..bytes.len()].copy_from_slice(bytes);
                u64::from_le_bytes(wide)
            }
        };
        let value = match kind {
            DataType::Bool => {
                ensure!(bits <= 1, "BOOL 需要 0 或 1");
                Self::Bool(bits == 1)
            }
            DataType::Int16 => Self::Int16(bits as i16),
            DataType::UInt16 => Self::UInt16(bits as u16),
            DataType::Int32 => Self::Int32(bits as i32),
            DataType::UInt32 => Self::UInt32(bits as u32),
            DataType::Int64 => Self::Int64(bits as i64),
            DataType::UInt64 => Self::UInt64(bits),
            DataType::Float => Self::Float(f32::from_bits(bits as u32)),
            DataType::Double => Self::Double(f64::from_bits(bits)),
            DataType::String | DataType::ByteArray => anyhow::bail!("不是定长标量"),
        };
        ensure!(value.is_finite(), "设备返回非有限浮点数");
        Ok(value)
    }

    pub fn is_finite(&self) -> bool {
        match self {
            Self::Float(number) => number.is_finite(),
            Self::Double(number) => number.is_finite(),
            _ => true,
        }
    }

    pub fn encode_scalar(&self, order: ByteOrder) -> Result<Vec<u8>> {
        ensure!(self.is_finite(), "写入值必须是有限数值");
        let bits = match self {
            Self::Bool(value) => u64::from(*value),
            Self::Int16(value) => *value as u64,
            Self::UInt16(value) => u64::from(*value),
            Self::Int32(value) => *value as u64,
            Self::UInt32(value) => u64::from(*value),
            Self::Int64(value) => *value as u64,
            Self::UInt64(value) => *value,
            Self::Float(value) => u64::from(value.to_bits()),
            Self::Double(value) => value.to_bits(),
            Self::String(_) | Self::ByteArray(_) => anyhow::bail!("不是定长标量"),
        };
        let width = self.data_type().scalar_width().expect("已验证定长标量");
        Ok(match order {
            ByteOrder::BigEndian => bits.to_be_bytes()[8 - width..].to_vec(),
            ByteOrder::LittleEndian => bits.to_le_bytes()[..width].to_vec(),
        })
    }
}
