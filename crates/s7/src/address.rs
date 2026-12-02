use anyhow::{Context, Result, bail, ensure};
use rs_snap7::{Address, Area, WordLen};
use wirehub_core::{DataType, Tag};

/// Translate a Siemens absolute address to one S7-ANY item.
pub(super) fn tag_address(tag: &Tag) -> Result<Address> {
    parse_address(&tag.address, tag.data_type)
        .with_context(|| format!("S7 点位地址 {} 无效", tag.address))
}

fn parse_address(input: &str, kind: DataType) -> Result<Address> {
    let input = input.trim();
    let absolute = input
        .strip_prefix('%')
        .unwrap_or(input)
        .to_ascii_uppercase();

    if let Some(block_address) = absolute.strip_prefix("DB") {
        let (block, address) = block_address
            .split_once('.')
            .context("地址应含 DB 号与偏移")?;
        let number = u16::try_from(decimal(block)?).context("DB 号超出范围")?;
        let offset = address
            .strip_prefix("DB")
            .context("偏移应以 DBX、DBW 或 DBD 开头")?;
        return address_in_area(Area::Db, number, offset, kind);
    }

    let (prefix, offset) = absolute
        .split_at_checked(1)
        .context("地址应以 DB、I、Q 或 M 开头")?;
    let area = match prefix {
        "I" => Area::Inputs,
        "Q" => Area::Outputs,
        "M" => Area::Markers,
        _ => bail!("地址应以 DB、I、Q 或 M 开头"),
    };
    address_in_area(area, 0, offset, kind)
}

fn address_in_area(area: Area, db: u16, offset: &str, kind: DataType) -> Result<Address> {
    match kind {
        DataType::Bool => {
            let bit_offset = if area == Area::Db {
                offset
                    .strip_prefix('X')
                    .context("BOOL 数据块地址应使用 DBX")?
            } else {
                offset
            };
            let (byte, bit) = bit_offset
                .split_once('.')
                .context("BOOL 地址应含字节和位偏移")?;
            let bit = decimal(bit)?;
            ensure!(bit <= 7, "位偏移应在 0–7 范围内");
            // S7-ANY encodes bit starts in bits even though the user enters a byte and bit pair.
            let start = decimal(byte)?
                .checked_mul(8)
                .and_then(|byte_in_bits| byte_in_bits.checked_add(bit))
                .context("位地址超出范围")?;
            Ok(Address::new(area, db, start, WordLen::Bit, 1)?)
        }
        DataType::Int16 | DataType::UInt16 => numeric_address(area, db, offset, 'W', 2),
        DataType::Int32 | DataType::UInt32 | DataType::Float => {
            numeric_address(area, db, offset, 'D', 4)
        }
        _ => bail!("S7 经典绝对地址仅支持 Bool、Int16、UInt16、Int32、UInt32 和 Float"),
    }
}

fn numeric_address(
    area: Area,
    db: u16,
    offset: &str,
    size_prefix: char,
    width: u16,
) -> Result<Address> {
    let byte = offset
        .strip_prefix(size_prefix)
        .with_context(|| format!("此数据类型需要 {size_prefix} 地址"))?;
    // Fetch raw bytes for numeric points. WireHub interprets their signedness and IEEE 754 format.
    Ok(Address::new(
        area,
        db,
        decimal(byte)?,
        WordLen::Byte,
        width,
    )?)
}

fn decimal(digits: &str) -> Result<u32> {
    ensure!(
        digits.bytes().all(|byte| byte.is_ascii_digit()),
        "地址偏移须为十进制整数"
    );
    digits.parse().context("地址偏移无效或超出范围")
}
