use anyhow::{Context, Result, ensure};
use opcua::{
    client::Session,
    types::{
        AttributeId, BrowseDescription, BrowseDirection, BrowseResult, ByteString, Identifier,
        NamespaceMap, NodeClass, NodeId, ObjectId, ReadValueId, ReferenceDescription,
        ReferenceTypeId, TimestampsToReturn, Variant,
    },
};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use std::{
    collections::{HashSet, VecDeque},
    str::FromStr,
    sync::Arc,
};
use wirehub_core::{BrowseEntry, DataType, Tag};

const NAMESPACE_ESCAPE: &AsciiSet = &CONTROLS.add(b'%').add(b';').add(b' ');
const MAX_NODES: usize = 1024;
const MAX_PAGES: usize = 32;
const BROWSE_BATCH: usize = 16;
const PAGE_SIZE: u32 = 64;

pub(super) struct NodeAddress {
    namespace: Option<String>,
    node: NodeId,
}

impl FromStr for NodeAddress {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        ensure!(
            text.len() <= 2048 && !text.chars().any(char::is_control),
            "节点地址过长或含控制字符"
        );
        let (uri, identifier) = if let Some(expanded) = text.strip_prefix("nsu=") {
            let (uri, identifier) = expanded.split_once(';').context("URI 后缺少节点标识符")?;
            let decoded = percent_decode_str(uri).decode_utf8()?.into_owned();
            ensure!(
                !decoded.is_empty() && !decoded.chars().any(char::is_control),
                "命名空间 URI 无效"
            );
            ensure!(
                !identifier.starts_with("ns="),
                "命名空间 URI 后应直接填写节点标识符"
            );
            (Some(decoded), identifier)
        } else {
            (None, text)
        };
        let node: NodeId = identifier
            .parse()
            .context("节点地址示例：nsu=urn:example:plc;s=Counter")?;
        ensure!(
            !node.is_null()
                || uri
                    .as_deref()
                    .is_some_and(|uri| uri != "http://opcfoundation.org/UA/"),
            "不能使用空节点标识符"
        );
        Ok(Self {
            namespace: uri,
            node,
        })
    }
}

pub(super) fn resolve(tag: &Tag, namespaces: &NamespaceMap) -> Result<NodeId> {
    let NodeAddress {
        namespace,
        mut node,
    } = tag.address.parse()?;
    if let Some(uri) = namespace {
        node.namespace = namespaces
            .get_index(&uri)
            .with_context(|| format!("服务器没有命名空间 {uri}"))?;
    }
    Ok(node)
}

fn portable_address(node: &NodeId, namespaces: &NamespaceMap) -> Option<String> {
    if node.namespace == 0 {
        return Some(node.to_string());
    }
    let (uri, _) = namespaces
        .known_namespaces()
        .iter()
        .find(|(_, index)| **index == node.namespace)?;
    let identifier = NodeId::new(0, node.identifier.clone());
    Some(format!(
        "nsu={};{identifier}",
        utf8_percent_encode(uri, NAMESPACE_ESCAPE)
    ))
}

pub(super) async fn browse(
    session: &Session,
    namespaces: &NamespaceMap,
) -> Result<Vec<BrowseEntry>> {
    let mut tree = BrowseTree::new();
    while !tree.limit_reached {
        let mut parents = tree.next_batch();
        if parents.is_empty() {
            break;
        }
        let descriptions: Vec<_> = parents
            .iter()
            .map(|parent| BrowseDescription {
                node_id: parent.node.clone(),
                browse_direction: BrowseDirection::Forward,
                reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
                include_subtypes: true,
                node_class_mask: NodeClass::Object as u32 | NodeClass::Variable as u32,
                result_mask: 63,
            })
            .collect();
        let mut pages = session.browse(&descriptions, PAGE_SIZE, None).await?;
        for turn in 0..MAX_PAGES {
            if pages.len() != parents.len() {
                let orphaned: Vec<_> = pages
                    .into_iter()
                    .map(|page| page.continuation_point)
                    .filter(|token| !token.is_null_or_empty())
                    .collect();
                release_continuations(session, &orphaned).await;
                anyhow::bail!("OPC UA 浏览页数量与请求不一致");
            }
            let (continuations, invalid) = tree.apply_pages(parents, pages, namespaces)?;
            release_continuations(session, &invalid).await;
            if continuations.is_empty() {
                break;
            }
            let (next_parents, tokens): (Vec<_>, Vec<_>) = continuations
                .into_iter()
                .map(|continuation| (continuation.parent, continuation.token))
                .unzip();
            if tree.limit_reached || turn + 1 == MAX_PAGES {
                release_continuations(session, &tokens).await;
                tree.limit_reached = true;
                break;
            }
            pages = match session.browse_next(false, &tokens).await {
                Ok(pages) => pages,
                Err(error) => {
                    release_continuations(session, &tokens).await;
                    return Err(error.into());
                }
            };
            parents = next_parents;
        }
    }
    if tree.limit_reached {
        tracing::info!("OPC UA 浏览达本地容量上限，其余节点可按 NodeId 手工添加");
    }

    read_browse_entries(session, namespaces, &tree.variables).await
}

async fn release_continuations(session: &Session, tokens: &[ByteString]) {
    if !tokens.is_empty()
        && let Err(error) = session.browse_next(true, tokens).await
    {
        tracing::debug!(%error, "释放 OPC UA 浏览续页失败");
    }
}

struct BrowseGroup {
    name: String,
    parent: Option<Arc<Self>>,
    depth: usize,
}

struct BrowseParent {
    node: NodeId,
    group: Option<Arc<BrowseGroup>>,
}

struct BrowseVariable {
    node: NodeId,
    name: Option<String>,
    group: Option<Arc<BrowseGroup>>,
}

struct BrowseContinuation {
    parent: BrowseParent,
    token: ByteString,
}

struct BrowseTree {
    seen: HashSet<NodeId>,
    pending: VecDeque<BrowseParent>,
    variables: Vec<BrowseVariable>,
    limit_reached: bool,
}

impl BrowseTree {
    fn new() -> Self {
        let root = ObjectId::ObjectsFolder.into();
        Self {
            seen: HashSet::from([root]),
            pending: VecDeque::from([BrowseParent {
                node: ObjectId::ObjectsFolder.into(),
                group: None,
            }]),
            variables: Vec::new(),
            limit_reached: false,
        }
    }

    fn next_batch(&mut self) -> Vec<BrowseParent> {
        let Some(first) = self.pending.front() else {
            return Vec::new();
        };
        // Complete every shallow branch and its continuation pages before reading children.
        // A repeated NodeId keeps the first path of the shortest depth and cycles stop at `seen`.
        let depth = first.depth();
        let count = self
            .pending
            .iter()
            .take(BROWSE_BATCH)
            .take_while(|parent| parent.depth() == depth)
            .count();
        self.pending.drain(..count).collect()
    }

    fn apply_pages(
        &mut self,
        parents: Vec<BrowseParent>,
        pages: Vec<BrowseResult>,
        namespaces: &NamespaceMap,
    ) -> Result<(Vec<BrowseContinuation>, Vec<ByteString>)> {
        ensure!(
            parents.len() == pages.len(),
            "OPC UA 浏览页数量与请求不一致"
        );
        let mut continuations = Vec::new();
        let mut invalid = Vec::new();
        for (parent, page) in parents.into_iter().zip(pages) {
            if page.status_code.is_bad() {
                tracing::debug!(status = %page.status_code, "跳过不可浏览的 OPC UA 分支");
                if !page.continuation_point.is_null_or_empty() {
                    invalid.push(page.continuation_point);
                }
                continue;
            }
            for reference in page.references.into_iter().flatten() {
                if self.limit_reached {
                    break;
                }
                self.add_reference(&parent, reference, namespaces);
            }
            if !page.continuation_point.is_null_or_empty() {
                // Only parents with an outstanding token are sent to BrowseNext, in token order.
                continuations.push(BrowseContinuation {
                    parent,
                    token: page.continuation_point,
                });
            }
        }
        Ok((continuations, invalid))
    }

    fn add_reference(
        &mut self,
        parent: &BrowseParent,
        reference: ReferenceDescription,
        namespaces: &NamespaceMap,
    ) {
        if !matches!(
            reference.node_class,
            NodeClass::Object | NodeClass::Variable
        ) {
            return;
        }
        let Some(node) = namespaces.resolve_node_id(&reference.node_id) else {
            return;
        };
        if node.as_ref() == &NodeId::from(ObjectId::Server) || self.seen.contains(node.as_ref()) {
            return;
        }
        if self.seen.len() == MAX_NODES {
            self.limit_reached = true;
            return;
        }
        let node = node.into_owned();
        self.seen.insert(node.clone());
        let name = reference
            .display_name
            .text
            .value()
            .as_ref()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                reference
                    .browse_name
                    .name
                    .value()
                    .as_ref()
                    .filter(|name| !name.trim().is_empty())
            })
            .cloned();
        match reference.node_class {
            NodeClass::Object => {
                let group = BrowseGroup {
                    name: name.unwrap_or_else(|| node.to_string()),
                    parent: parent.group.clone(),
                    depth: parent.depth() + 1,
                };
                self.pending.push_back(BrowseParent {
                    node,
                    group: Some(Arc::new(group)),
                });
            }
            NodeClass::Variable => self.variables.push(BrowseVariable {
                node,
                name,
                group: parent.group.clone(),
            }),
            _ => {}
        }
    }
}

impl BrowseParent {
    fn depth(&self) -> usize {
        self.group.as_ref().map_or(0, |group| group.depth)
    }
}

fn group_path(mut group: Option<&BrowseGroup>) -> Vec<String> {
    let mut names = Vec::with_capacity(group.map_or(0, |group| group.depth));
    while let Some(segment) = group {
        names.push(segment.name.clone());
        group = segment.parent.as_deref();
    }
    names.reverse();
    names
}

async fn read_browse_entries(
    session: &Session,
    namespaces: &NamespaceMap,
    variables: &[BrowseVariable],
) -> Result<Vec<BrowseEntry>> {
    let mut entries = Vec::new();
    tracing::debug!(variables = variables.len(), "读取 OPC UA 节点元数据");
    for group in variables.chunks(32) {
        let requests: Vec<_> = group
            .iter()
            .flat_map(|variable| {
                [AttributeId::DataType, AttributeId::ValueRank].map(|attribute_id| ReadValueId {
                    node_id: variable.node.clone(),
                    attribute_id: attribute_id as u32,
                    ..Default::default()
                })
            })
            .collect();
        let replies = session
            .read(&requests, TimestampsToReturn::Neither, 0.)
            .await?;
        ensure!(
            replies.len() == requests.len(),
            "OPC UA 浏览属性返回数量与请求不一致"
        );
        let (pairs, _) = replies.as_chunks::<2>();
        for (variable, reply) in group.iter().zip(pairs) {
            let (Some(Variant::NodeId(kind)), Some(Variant::Int32(rank))) =
                (&reply[0].value, &reply[1].value)
            else {
                continue;
            };
            if reply
                .iter()
                .any(|item| item.status.is_some_and(|status| status.is_bad()))
                || !matches!(*rank, -3..=-1)
            {
                continue;
            }
            if let (Some(address), Some(data_type)) = (
                portable_address(&variable.node, namespaces),
                built_in_type(kind),
            ) {
                entries.push(BrowseEntry {
                    address,
                    name: variable.name.clone(),
                    data_type: Some(data_type),
                    group_path: group_path(variable.group.as_deref()),
                });
            }
        }
    }
    Ok(entries)
}

fn built_in_type(node: &NodeId) -> Option<DataType> {
    let Identifier::Numeric(id) = node.identifier else {
        return None;
    };
    if node.namespace != 0 {
        return None;
    }
    use opcua::types::DataTypeId;
    let kind = match DataTypeId::try_from(id).ok()? {
        DataTypeId::Boolean => DataType::Bool,
        DataTypeId::Int16 => DataType::Int16,
        DataTypeId::UInt16 => DataType::UInt16,
        DataTypeId::Int32 => DataType::Int32,
        DataTypeId::UInt32 => DataType::UInt32,
        DataTypeId::Int64 => DataType::Int64,
        DataTypeId::UInt64 => DataType::UInt64,
        DataTypeId::Float => DataType::Float,
        DataTypeId::Double => DataType::Double,
        DataTypeId::String => DataType::String,
        DataTypeId::ByteString => DataType::ByteArray,
        _ => return None,
    };
    Some(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wirehub_core::Access;

    #[test]
    fn browse_keeps_shortest_group_path_across_continuations_and_cycles() {
        use opcua::types::{BrowseResult, ReferenceDescription};

        let namespace = NamespaceMap::new();
        let mut tree = BrowseTree::new();
        let root = tree.next_batch();
        tree.apply_pages(
            root,
            vec![BrowseResult {
                references: Some(vec![object("First", 8001), object("Second", 8002)]),
                ..Default::default()
            }],
            &namespace,
        )
        .unwrap();

        let same_depth = tree.next_batch();
        let (continuations, _) = tree
            .apply_pages(
                same_depth,
                vec![
                    BrowseResult {
                        references: Some(vec![object("Nested", 8003)]),
                        ..Default::default()
                    },
                    BrowseResult {
                        continuation_point: ByteString::from(vec![2]),
                        ..Default::default()
                    },
                ],
                &namespace,
            )
            .unwrap();
        let continued_parents = continuations.into_iter().map(|page| page.parent).collect();
        tree.apply_pages(
            continued_parents,
            vec![BrowseResult {
                references: Some(vec![ReferenceDescription {
                    node_id: NodeId::new(0, 8100_u32).into(),
                    node_class: NodeClass::Variable,
                    ..Default::default()
                }]),
                ..Default::default()
            }],
            &namespace,
        )
        .unwrap();

        let nested = tree.next_batch();
        tree.apply_pages(
            nested,
            vec![BrowseResult {
                references: Some(vec![
                    object("Cycle to first", 8001),
                    ReferenceDescription {
                        node_id: NodeId::new(0, 8100_u32).into(),
                        node_class: NodeClass::Variable,
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }],
            &namespace,
        )
        .unwrap();

        assert!(tree.next_batch().is_empty());
        assert_eq!(tree.variables.len(), 1);
        assert_eq!(group_path(tree.variables[0].group.as_deref()), ["Second"]);

        fn object(name: &str, id: u32) -> ReferenceDescription {
            ReferenceDescription {
                node_id: NodeId::new(0, id).into(),
                node_class: NodeClass::Object,
                display_name: name.into(),
                ..Default::default()
            }
        }
    }

    #[test]
    fn encoded_namespace_addresses_survive_an_index_change() -> Result<()> {
        let uri = "urn:example:area;machine%2F01";
        let mut initial = NamespaceMap::new();
        let initial_index = initial.add_namespace(uri);
        let address = portable_address(&NodeId::new(initial_index, "counter;batch"), &initial)
            .context("未生成可移植地址")?;
        assert_eq!(
            address,
            "nsu=urn:example:area%3Bmachine%252F01;s=counter;batch"
        );
        let tag = Tag::new("Counter".into(), address, DataType::Int32, Access::ReadOnly);
        let mut restarted = NamespaceMap::new();
        restarted.add_namespace("urn:other:driver");
        let new_index = restarted.add_namespace(uri);
        assert_ne!(new_index, initial_index);
        assert_eq!(
            resolve(&tag, &restarted)?,
            NodeId::new(new_index, "counter;batch")
        );
        Ok(())
    }
}
