use std::{ffi::c_void, mem::MaybeUninit, ptr, slice};

use anyhow::{Result, ensure};

use super::tree::{Kind, MAX_NODES, MAX_SCALAR_BYTES, Node, Scalar};

// Quoting may expand control characters and block collections add indentation.
const MAX_OUTPUT_BYTES: usize = MAX_SCALAR_BYTES * 6 + MAX_NODES * 256;

pub(super) fn normalize(root: &Node) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut storage = MaybeUninit::<unsafe_libyaml::yaml_emitter_t>::uninit();
    let pointer = storage.as_mut_ptr();
    // SAFETY: The emitter is initialized at this address and deleted before
    // the output buffer is moved. Only its synchronous handler writes bytes.
    unsafe {
        ensure!(
            unsafe_libyaml::yaml_emitter_initialize(pointer).ok,
            "could not initialize YAML emitter"
        );
        unsafe_libyaml::yaml_emitter_set_output(
            pointer,
            write_output,
            (&mut bytes as *mut Vec<u8>).cast(),
        );
        unsafe_libyaml::yaml_emitter_set_unicode(pointer, true);
        unsafe_libyaml::yaml_emitter_set_width(pointer, -1);
        let mut emitter = Emitter(pointer);
        let result = emitter.document(root);
        unsafe_libyaml::yaml_emitter_delete(pointer);
        result?;
    }
    Ok(bytes)
}

unsafe fn write_output(data: *mut c_void, buffer: *mut u8, size: u64) -> i32 {
    let Ok(size) = usize::try_from(size) else {
        return 0;
    };
    if size == 0 {
        return 1;
    }
    // SAFETY: The emitter supplies a live output buffer and the unique Vec
    // passed as its handler data. The two regions do not overlap.
    let (output, bytes) = unsafe {
        (
            &mut *data.cast::<Vec<u8>>(),
            slice::from_raw_parts(buffer, size),
        )
    };
    if size > MAX_OUTPUT_BYTES.saturating_sub(output.len()) || output.try_reserve(size).is_err() {
        return 0;
    }
    output.extend_from_slice(bytes);
    1
}

struct Emitter(*mut unsafe_libyaml::yaml_emitter_t);

impl Emitter {
    fn document(&mut self, root: &Node) -> Result<()> {
        use unsafe_libyaml::*;
        // SAFETY: Only yaml's event initializers receive the temporary output
        // pointer, and the tag/version directive pointers are null.
        self.event(|event| unsafe {
            yaml_stream_start_event_initialize(event, YAML_UTF8_ENCODING).ok
        })?;
        self.event(|event| unsafe {
            yaml_document_start_event_initialize(
                event,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                true,
            )
            .ok
        })?;
        self.node(root)?;
        self.event(|event| unsafe { yaml_document_end_event_initialize(event, true).ok })?;
        self.event(|event| unsafe { yaml_stream_end_event_initialize(event).ok })
    }

    fn node(&mut self, node: &Node) -> Result<()> {
        use unsafe_libyaml::*;
        match &node.kind {
            Kind::Scalar(scalar) => self.scalar(scalar),
            Kind::Mapping(mapping) => {
                // SAFETY: Normalization expands aliases and uses implicit map tags.
                self.event(|event| unsafe {
                    yaml_mapping_start_event_initialize(
                        event,
                        ptr::null(),
                        ptr::null(),
                        true,
                        YAML_BLOCK_MAPPING_STYLE,
                    )
                    .ok
                })?;
                for (key, value) in &mapping.entries {
                    self.node(key)?;
                    self.node(value)?;
                }
                // SAFETY: The event pointer has writable storage.
                self.event(|event| unsafe { yaml_mapping_end_event_initialize(event).ok })
            }
            Kind::Sequence(items) => {
                // SAFETY: Normalization expands aliases and uses implicit sequence tags.
                self.event(|event| unsafe {
                    yaml_sequence_start_event_initialize(
                        event,
                        ptr::null(),
                        ptr::null(),
                        true,
                        YAML_BLOCK_SEQUENCE_STYLE,
                    )
                    .ok
                })?;
                for item in items {
                    self.node(item)?;
                }
                // SAFETY: The event pointer has writable storage.
                self.event(|event| unsafe { yaml_sequence_end_event_initialize(event).ok })
            }
        }
    }

    fn scalar(&mut self, scalar: &Scalar) -> Result<()> {
        use unsafe_libyaml::*;
        // Let typed string fields read the original lexeme regardless of
        // scalar tag syntax. The matrix renderer retains the original tag.
        let tag = if scalar.emit_as_string {
            Some(c"tag:yaml.org,2002:str")
        } else {
            scalar.tag
        };
        let style = if scalar.plain && !scalar.emit_as_string {
            YAML_PLAIN_SCALAR_STYLE
        } else {
            YAML_DOUBLE_QUOTED_SCALAR_STYLE
        };
        let data = if tag.is_none() && scalar.plain && scalar.text.is_empty() {
            b"null"
        } else {
            scalar.text.as_bytes()
        };
        let length = i32::try_from(data.len())?;
        let tag_pointer = tag.map_or(ptr::null(), |tag| tag.as_ptr().cast());
        self.event(|event| {
            // SAFETY: Both buffers remain live during the call. The scalar
            // initializer copies them and receives the exact scalar length.
            unsafe {
                yaml_scalar_event_initialize(
                    event,
                    ptr::null(),
                    tag_pointer,
                    data.as_ptr(),
                    length,
                    tag.is_none(),
                    tag.is_none(),
                    style,
                )
                .ok
            }
        })
    }

    fn event(
        &mut self,
        initialize: impl FnOnce(*mut unsafe_libyaml::yaml_event_t) -> bool,
    ) -> Result<()> {
        let mut storage = MaybeUninit::<unsafe_libyaml::yaml_event_t>::uninit();
        let event = storage.as_mut_ptr();
        ensure!(initialize(event), "could not initialize YAML output event");
        // SAFETY: Initialization succeeded and the emitter takes ownership
        // of the event buffer fields on both success and failure.
        ensure!(
            unsafe { unsafe_libyaml::yaml_emitter_emit(self.0, event) }.ok,
            "could not normalize workflow YAML"
        );
        Ok(())
    }
}
