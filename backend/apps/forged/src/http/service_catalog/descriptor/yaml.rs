use serde::de::{
    DeserializeSeed, Deserializer, EnumAccess, Error, IgnoredAny, MapAccess, SeqAccess, Unexpected,
    VariantAccess, Visitor,
};
use serde_yaml::{Mapping, Value};

pub(super) fn project<'de, D: Deserializer<'de>>(document: D) -> Result<Value, D::Error> {
    CatalogMapping::document(Fields::Descriptor).deserialize(document)
}

#[derive(Clone, Copy)]
enum Fields {
    Descriptor,
    Metadata,
    Spec,
}

#[derive(Clone, Copy)]
struct CatalogMapping {
    fields: Fields,
    accepts_merge_sequence: bool,
}

impl CatalogMapping {
    fn document(fields: Fields) -> Self {
        Self {
            fields,
            accepts_merge_sequence: false,
        }
    }
}

impl<'de> DeserializeSeed<'de> for CatalogMapping {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for CatalogMapping {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a mapping of catalog fields")
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Value, A::Error> {
        let (_, variant) = data.variant::<IgnoredAny>()?;
        variant.newtype_variant_seed(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let mut fields = Mapping::new();
        while let Some(key) = input.next_key::<String>()? {
            let value = match (self.fields, key.as_str()) {
                (_, "<<") => input.next_value_seed(Self {
                    accepts_merge_sequence: true,
                    ..self
                })?,
                (Fields::Descriptor, "metadata") => {
                    input.next_value_seed(Self::document(Fields::Metadata))?
                }
                (Fields::Descriptor, "spec") => {
                    input.next_value_seed(Self::document(Fields::Spec))?
                }
                (Fields::Descriptor, "apiVersion" | "kind")
                | (Fields::Metadata, "name" | "title" | "description")
                | (Fields::Spec, "type" | "lifecycle" | "owner" | "system") => {
                    // Read scalar text as written, including values such as name: 01.
                    input
                        .next_value::<Option<String>>()?
                        .map_or(Value::Null, Value::String)
                }
                _ => {
                    input.next_value::<IgnoredAny>()?;
                    continue;
                }
            };
            if fields.insert(Value::String(key), value).is_some() {
                return Err(A::Error::custom("duplicate catalog field"));
            }
        }
        // Each merge source has already resolved its own inheritance. Unknown
        // fields stay outside the projection, so their content stays inert.
        let mut projected = Value::Mapping(fields);
        projected.apply_merge().map_err(A::Error::custom)?;
        Ok(projected)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        if !self.accepts_merge_sequence {
            return Err(A::Error::invalid_type(Unexpected::Seq, &self));
        }
        let mut sources = Vec::new();
        while let Some(source) = input.next_element_seed(Self::document(self.fields))? {
            sources.push(source);
        }
        Ok(Value::Sequence(sources))
    }
}
