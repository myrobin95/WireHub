use super::{MAX_ROWS, TagImportRow, read_point_table};
use anyhow::{Context, Result, bail, ensure};
use roxmltree::{Document, Node, ParsingOptions};
use std::path::Path;
use wirehub_core::{Access, DataType, Project};

/// Convert an Openness PLC tag table into configuration rows for the selected classic S7 device.
/// The caller validates the entire preview before applying it to the workspace.
pub(super) fn read_tia_rows(
    path: &Path,
    project: &Project,
    selected_device: &str,
) -> Result<Vec<TagImportRow>> {
    ensure!(
        project.channels.iter().any(|channel| {
            channel.driver == "siemens-s7"
                && channel
                    .devices
                    .iter()
                    .any(|device| device.id == selected_device)
        }),
        "导入 TIA Portal XML 前请先选中 Siemens S7 设备"
    );

    let bytes = read_point_table(path, "TIA Portal XML")?;
    let xml = std::str::from_utf8(&bytes).context("TIA Portal XML 文件必须为 UTF-8")?;
    let document = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 500_000,
        },
    )
    .context("无法解析 TIA Portal XML")?;
    let root = document.root_element();
    ensure!(
        root.has_tag_name("Document"),
        "请选择 Openness 导出的 PLC 变量表 XML"
    );

    let mut rows = Vec::new();
    for table in root
        .children()
        .filter(|node| node.has_tag_name("SW.Tags.PlcTagTable"))
    {
        let group = property(table, "Name").context("TIA Portal XML 变量表缺少表名")?;
        for entry in child(table, "ObjectList")
            .into_iter()
            .flat_map(|objects| objects.children())
            .filter(|node| node.has_tag_name("SW.Tags.PlcTag"))
        {
            ensure!(
                rows.len() < MAX_ROWS,
                "TIA Portal XML 最多包含 {MAX_ROWS} 个 Tag"
            );
            let row = tag_row(entry, group, selected_device).with_context(|| {
                let line = document.text_pos_at(entry.range().start).row;
                format!("TIA Portal XML 第 {line} 行，变量表 {group}")
            })?;
            rows.push(row);
        }
    }
    ensure!(!rows.is_empty(), "TIA Portal XML 未包含 PLC 变量表的 Tag");
    Ok(rows)
}

fn tag_row(entry: Node<'_, '_>, group: &str, selected_device: &str) -> Result<TagImportRow> {
    let name = property(entry, "Name").context("PLC 变量缺少名称")?;
    let address =
        property(entry, "LogicalAddress").with_context(|| format!("变量 {name} 缺少绝对地址"))?;
    let declared_type =
        property(entry, "DataTypeName").with_context(|| format!("变量 {name} 缺少数据类型"))?;
    let data_type = match declared_type.to_ascii_lowercase().as_str() {
        "bool" => DataType::Bool,
        "int" => DataType::Int16,
        "uint" | "word" => DataType::UInt16,
        "dint" => DataType::Int32,
        "udint" | "dword" => DataType::UInt32,
        "real" => DataType::Float,
        _ => bail!("变量 {name} 的类型 {declared_type} 不受经典 S7 驱动支持"),
    };
    Ok(TagImportRow {
        device_id: selected_device.to_owned(),
        group: group.to_owned(),
        tag_name: name.to_owned(),
        address: address.to_owned(),
        data_type,
        // TIA external access flags do not grant write permission in WireHub.
        access: Access::ReadOnly,
        tag_id: None,
        scan_ms: None,
        unit: String::new(),
        description: comment(entry).unwrap_or_default().to_owned(),
    })
}

fn child<'a, 'input>(parent: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    parent.children().find(|node| node.has_tag_name(name))
}

fn property<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(child(node, "AttributeList")?, name)?
        .text()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn comment<'a>(entry: Node<'a, '_>) -> Option<&'a str> {
    let comment = child(entry, "ObjectList")?.children().find(|node| {
        node.has_tag_name("MultilingualText")
            && node.attribute("CompositionName") == Some("Comment")
    })?;
    let mut fallback = None;
    for item in child(comment, "ObjectList")?
        .children()
        .filter(|node| node.has_tag_name("MultilingualTextItem"))
    {
        if let Some(text) = property(item, "Text") {
            if property(item, "Culture")
                .is_some_and(|culture| culture.eq_ignore_ascii_case("zh-CN"))
            {
                return Some(text);
            }
            fallback.get_or_insert(text);
        }
    }
    fallback
}
