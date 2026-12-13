use std::{
    collections::{HashMap, HashSet},
    ffi::CStr,
    mem::MaybeUninit,
    slice, str,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};

use super::legacy_scalar;

const MAX_EVENTS: usize = 65_536;
pub(super) const MAX_NODES: usize = 32_768;
pub(super) const MAX_SCALAR_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 64;

const STRING_TAG: &CStr = c"tag:yaml.org,2002:str";
pub(super) const TIMESTAMP_TAG: &CStr = c"tag:yaml.org,2002:timestamp";
const MERGE_TAG: &CStr = c"tag:yaml.org,2002:merge";

pub(super) type NodeRef = Arc<Node>;
pub(super) type Pair = (NodeRef, NodeRef);

pub(super) struct Document {
    pub(super) root: NodeRef,
    pub(super) needs_normalization: bool,
}

pub(super) struct Node {
    pub(super) kind: Kind,
    // Keep the cost of the expanded input, even after removing merge keys.
    cost: Cost,
}

pub(super) enum Kind {
    Scalar(Scalar),
    Mapping(Mapping),
    Sequence(Vec<NodeRef>),
}

pub(super) struct Mapping {
    pub(super) entries: Vec<Pair>,
    explicit_count: usize,
    pub(super) merge: Option<NodeRef>,
}

impl Mapping {
    pub(super) fn explicit(&self) -> &[Pair] {
        &self.entries[..self.explicit_count]
    }
}

pub(super) struct Scalar {
    pub(super) text: String,
    pub(super) tag: Option<&'static CStr>,
    pub(super) plain: bool,
    pub(super) emit_as_string: bool,
}

impl Scalar {
    fn is_merge(&self) -> bool {
        self.text == "<<" && (self.tag == Some(MERGE_TAG) || (self.tag.is_none() && self.plain))
    }

    pub(super) fn tag_name(&self) -> Option<&'static str> {
        self.tag.and_then(|tag| tag.to_str().ok())
    }
}

impl Node {
    pub(super) fn field(&self, name: &str) -> Option<&Node> {
        let Kind::Mapping(mapping) = &self.kind else {
            return None;
        };
        mapping.entries.iter().find_map(|(key, value)| {
            matches!(&key.kind, Kind::Scalar(scalar) if scalar.text == name)
                .then_some(value.as_ref())
        })
    }
}

#[derive(Clone, Copy)]
struct Cost {
    nodes: usize,
    bytes: usize,
    depth: usize,
}

impl Cost {
    fn node(bytes: usize) -> Self {
        Self {
            nodes: 1,
            bytes,
            depth: 1,
        }
    }

    fn add_child(&mut self, child: Self) -> Result<()> {
        self.nodes += child.nodes;
        self.bytes += child.bytes;
        self.depth = self.depth.max(child.depth + 1);
        ensure!(
            self.nodes <= MAX_NODES && self.bytes <= MAX_SCALAR_BYTES && self.depth <= MAX_DEPTH,
            "workflow exceeds YAML expansion limits"
        );
        Ok(())
    }
}

struct Child {
    node: NodeRef,
    merge_key: bool,
}

struct Frame {
    anchor: Option<Vec<u8>>,
    children: Vec<Child>,
    mapping: bool,
    cost: Cost,
}

#[derive(Default)]
struct Builder {
    frames: Vec<Frame>,
    anchors: HashMap<Vec<u8>, Option<NodeRef>>,
    root: Option<NodeRef>,
    document_seen: bool,
    needs_normalization: bool,
}

impl Builder {
    fn begin_anchor(&mut self, anchor: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let anchor = anchor.to_vec();
        ensure!(
            !matches!(self.anchors.insert(anchor.clone(), None), Some(None)),
            "YAML anchor redefines an unfinished node"
        );
        Ok(Some(anchor))
    }

    fn scalar(
        &mut self,
        anchor: Option<&[u8]>,
        tag: Option<&[u8]>,
        text: &str,
        plain: bool,
    ) -> Result<()> {
        let anchor = self.begin_anchor(anchor)?;
        let tag = scalar_tag(tag)?;
        let emit_as_string = match tag {
            None => false,
            Some(tag) if tag == STRING_TAG || tag == MERGE_TAG => false,
            Some(tag) => {
                let tag = tag.to_str()?;
                legacy_scalar::render(text, Some(tag), plain)?;
                let value = format!("!<{tag}> {}", serde_json::to_string(text)?);
                serde_yaml::from_str::<serde_yaml::Value>(&value).is_err()
                    || tag == "tag:yaml.org,2002:timestamp"
            }
        };
        self.needs_normalization |= emit_as_string;
        let scalar = Scalar {
            text: text.to_owned(),
            tag,
            plain,
            emit_as_string,
        };
        let merge_key = scalar.is_merge();
        let node = Arc::new(Node {
            kind: Kind::Scalar(scalar),
            cost: Cost::node(text.len()),
        });
        self.complete(anchor, Child { node, merge_key })
    }

    fn collection(&mut self, anchor: Option<&[u8]>, mapping: bool) -> Result<()> {
        ensure!(self.frames.len() < MAX_DEPTH, "workflow YAML is too deep");
        let anchor = self.begin_anchor(anchor)?;
        self.frames.push(Frame {
            anchor,
            children: Vec::new(),
            mapping,
            cost: Cost::node(0),
        });
        Ok(())
    }

    fn end_collection(&mut self) -> Result<()> {
        let frame = self
            .frames
            .pop()
            .context("unexpected YAML collection end")?;
        let kind = if frame.mapping {
            Kind::Mapping(self.merge_entries(frame.children)?)
        } else {
            Kind::Sequence(frame.children.into_iter().map(|child| child.node).collect())
        };
        let node = Arc::new(Node {
            kind,
            cost: frame.cost,
        });
        self.complete(
            frame.anchor,
            Child {
                node,
                merge_key: false,
            },
        )
    }

    fn alias(&mut self, anchor: &[u8]) -> Result<()> {
        let node = self
            .anchors
            .get(anchor)
            .and_then(Option::as_ref)
            .context("YAML alias references a missing or unfinished anchor")?
            .clone();
        self.complete(
            None,
            Child {
                node,
                merge_key: false,
            },
        )
    }

    fn complete(&mut self, anchor: Option<Vec<u8>>, child: Child) -> Result<()> {
        if let Some(anchor) = anchor {
            self.anchors.insert(anchor, Some(child.node.clone()));
        }
        if let Some(parent) = self.frames.last_mut() {
            parent.cost.add_child(child.node.cost)?;
            parent.children.push(child);
        } else {
            ensure!(
                self.root.is_none(),
                "workflow must contain one YAML document"
            );
            self.root = Some(child.node);
        }
        Ok(())
    }

    fn merge_entries(&mut self, children: Vec<Child>) -> Result<Mapping> {
        let mut entries = Vec::with_capacity(children.len() / 2);
        let mut merge = None;
        let mut pairs = children.into_iter();
        while let Some(key) = pairs.next() {
            let value = pairs.next().context("YAML mapping key has no value")?;
            if key.merge_key {
                ensure!(
                    merge.replace(value.node).is_none(),
                    "duplicate YAML merge key"
                );
            } else {
                entries.push((key.node, value.node));
            }
        }
        let explicit_count = entries.len();
        let Some(merge) = merge else {
            return Ok(Mapping {
                entries,
                explicit_count,
                merge,
            });
        };
        self.needs_normalization = true;
        let mut keys = entries
            .iter()
            .map(|(key, _)| lexical_key(key).map(str::to_owned))
            .collect::<Result<HashSet<_>>>()?;
        match &merge.kind {
            Kind::Mapping(defaults) => insert_defaults(&mut entries, &mut keys, &defaults.entries)?,
            Kind::Sequence(sources) => {
                for source in sources {
                    let Kind::Mapping(defaults) = &source.kind else {
                        bail!("YAML merge sequence must contain mappings");
                    };
                    insert_defaults(&mut entries, &mut keys, &defaults.entries)?;
                }
            }
            Kind::Scalar(_) => bail!("YAML merge source must be a mapping or sequence of mappings"),
        }
        Ok(Mapping {
            entries,
            explicit_count,
            merge: Some(merge),
        })
    }

    /// The parser owns the initialized event and all its pointers until deletion.
    unsafe fn accept(&mut self, event: &unsafe_libyaml::yaml_event_t) -> Result<()> {
        use unsafe_libyaml::*;
        // SAFETY: The event type identifies the initialized union member. All
        // retained strings are copied before the event is deleted.
        unsafe {
            match event.type_ {
                YAML_DOCUMENT_START_EVENT => {
                    let document = event.data.document_start;
                    ensure!(
                        document.version_directive.is_null()
                            && document.tag_directives.start == document.tag_directives.end
                            && !self.document_seen,
                        "workflow YAML must have one document and no directives"
                    );
                    self.document_seen = true;
                }
                YAML_SCALAR_EVENT => {
                    let scalar = event.data.scalar;
                    let size =
                        usize::try_from(scalar.length).context("YAML scalar is too large")?;
                    ensure!(size <= MAX_SCALAR_BYTES, "YAML scalar is too large");
                    let text = if size == 0 {
                        ""
                    } else {
                        str::from_utf8(slice::from_raw_parts(scalar.value, size))?
                    };
                    self.scalar(
                        event_name(event, scalar.anchor),
                        event_name(event, scalar.tag),
                        text,
                        scalar.style == YAML_PLAIN_SCALAR_STYLE,
                    )?;
                }
                YAML_ALIAS_EVENT => {
                    let alias =
                        event_name(event, event.data.alias.anchor).context("missing YAML alias")?;
                    self.alias(alias)?;
                }
                YAML_MAPPING_START_EVENT => {
                    let map = event.data.mapping_start;
                    ensure!(
                        event_name(event, map.tag)
                            .is_none_or(|tag| tag == b"tag:yaml.org,2002:map"),
                        "unsupported YAML mapping tag"
                    );
                    self.collection(event_name(event, map.anchor), true)?;
                }
                YAML_SEQUENCE_START_EVENT => {
                    let sequence = event.data.sequence_start;
                    ensure!(
                        event_name(event, sequence.tag)
                            .is_none_or(|tag| tag == b"tag:yaml.org,2002:seq"),
                        "unsupported YAML sequence tag"
                    );
                    self.collection(event_name(event, sequence.anchor), false)?;
                }
                YAML_MAPPING_END_EVENT | YAML_SEQUENCE_END_EVENT => self.end_collection()?,
                _ => {}
            }
        }
        Ok(())
    }
}

fn scalar_tag(tag: Option<&[u8]>) -> Result<Option<&'static CStr>> {
    Ok(Some(match tag {
        None => return Ok(None),
        Some(b"tag:yaml.org,2002:str") => STRING_TAG,
        Some(b"tag:yaml.org,2002:int") => c"tag:yaml.org,2002:int",
        Some(b"tag:yaml.org,2002:float") => c"tag:yaml.org,2002:float",
        Some(b"tag:yaml.org,2002:bool") => c"tag:yaml.org,2002:bool",
        Some(b"tag:yaml.org,2002:null") => c"tag:yaml.org,2002:null",
        Some(b"tag:yaml.org,2002:merge") => MERGE_TAG,
        Some(b"tag:yaml.org,2002:timestamp") => TIMESTAMP_TAG,
        Some(_) => bail!("unsupported YAML scalar tag"),
    }))
}

fn lexical_key(key: &Node) -> Result<&str> {
    let Kind::Scalar(scalar) = &key.kind else {
        bail!("YAML merges require scalar mapping keys");
    };
    Ok(&scalar.text)
}

fn insert_defaults(
    entries: &mut Vec<Pair>,
    keys: &mut HashSet<String>,
    defaults: &[Pair],
) -> Result<()> {
    let mut inherited = HashSet::with_capacity(defaults.len());
    for (key, value) in defaults {
        let key_text = lexical_key(key)?;
        ensure!(inherited.insert(key_text), "duplicate YAML mapping key");
        if keys.insert(key_text.to_owned()) {
            entries.push((key.clone(), value.clone()));
        }
    }
    Ok(())
}

/// The pointer is null or a C string owned by this live event.
unsafe fn event_name(_event: &unsafe_libyaml::yaml_event_t, pointer: *const u8) -> Option<&[u8]> {
    if pointer.is_null() {
        None
    } else {
        // SAFETY: All callers pass an initialized event's anchor or tag.
        Some(unsafe { CStr::from_ptr(pointer.cast()).to_bytes() })
    }
}

pub(super) fn parse(source: &[u8]) -> Result<Document> {
    let mut storage = MaybeUninit::<unsafe_libyaml::yaml_parser_t>::uninit();
    let parser = storage.as_mut_ptr();
    // SAFETY: The parser remains at this address and the input outlives it.
    unsafe {
        ensure!(
            unsafe_libyaml::yaml_parser_initialize(parser).ok,
            "could not initialize YAML parser"
        );
        unsafe_libyaml::yaml_parser_set_encoding(parser, unsafe_libyaml::YAML_UTF8_ENCODING);
        unsafe_libyaml::yaml_parser_set_input_string(parser, source.as_ptr(), source.len() as u64);
        let result = parse_events(parser);
        unsafe_libyaml::yaml_parser_delete(parser);
        result
    }
}

unsafe fn parse_events(parser: *mut unsafe_libyaml::yaml_parser_t) -> Result<Document> {
    let mut builder = Builder::default();
    for _ in 0..MAX_EVENTS {
        let mut storage = MaybeUninit::<unsafe_libyaml::yaml_event_t>::uninit();
        let event = storage.as_mut_ptr();
        // SAFETY: The caller holds the initialized parser. Each event is
        // deleted after its data has been copied, including rejected events.
        unsafe {
            ensure!(
                unsafe_libyaml::yaml_parser_parse(parser, event).ok,
                "invalid workflow YAML"
            );
            let end = (*event).type_ == unsafe_libyaml::YAML_STREAM_END_EVENT;
            let accepted = builder.accept(&*event);
            unsafe_libyaml::yaml_event_delete(event);
            accepted?;
            if end {
                ensure!(
                    builder.document_seen && builder.frames.is_empty(),
                    "incomplete workflow YAML"
                );
                return Ok(Document {
                    root: builder.root.context("workflow YAML has no root")?,
                    needs_normalization: builder.needs_normalization,
                });
            }
        }
    }
    bail!("workflow YAML has too many parser events")
}
