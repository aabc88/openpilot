//! Cap'n Proto Event schema introspection matching `features/dashcam/replay_schema.py`.
use super::semantics::{
    field_semantics, group_definitions, registry_provenance, registry_versions, service_semantics,
    statistics_policy_definitions,
};
use capnp::{
    dynamic_value,
    introspect::TypeVariant,
    schema::{EnumSchema, Field, StructSchema},
    schema_capnp::field as schema_field,
};
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::services;
use serde_json::{json, Map, Value as JsonValue};
use std::{
    collections::HashSet,
    sync::OnceLock,
};

#[derive(Clone, Debug)]
pub struct ServiceEntry {
    pub service: String,
    pub header: Map<String, JsonValue>,
    pub fields: Vec<JsonValue>,
}

fn type_variant_name(variant: &TypeVariant) -> &'static str {
    match variant {
        TypeVariant::Void => "void",
        TypeVariant::Bool => "bool",
        TypeVariant::Int8 => "int8",
        TypeVariant::Int16 => "int16",
        TypeVariant::Int32 => "int32",
        TypeVariant::Int64 => "int64",
        TypeVariant::UInt8 => "uint8",
        TypeVariant::UInt16 => "uint16",
        TypeVariant::UInt32 => "uint32",
        TypeVariant::UInt64 => "uint64",
        TypeVariant::Float32 => "float32",
        TypeVariant::Float64 => "float64",
        TypeVariant::Text => "text",
        TypeVariant::Data => "data",
        TypeVariant::Struct(_) => "struct",
        TypeVariant::AnyPointer => "anyPointer",
        TypeVariant::Capability => "interface",
        TypeVariant::Enum(_) => "enum",
        TypeVariant::List(_) => "list",
    }
}

fn enum_values(raw: capnp::introspect::RawEnumSchema) -> Vec<JsonValue> {
    let schema = EnumSchema::new(raw);
    let Ok(enumerants) = schema.get_enumerants() else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for enumerant in enumerants.iter() {
        let name = enumerant
            .get_proto()
            .get_name()
            .ok()
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        rows.push(json!({
            "name": name,
            "value": enumerant.get_ordinal(),
        }));
    }
    rows
}

fn field_row(
    service: &str,
    path: &str,
    capnp_type: &str,
    enum_vals: Vec<JsonValue>,
) -> JsonValue {
    let mut map = Map::new();
    map.insert("path".into(), json!(path));
    map.insert("type".into(), json!(capnp_type));
    map.insert("enumValues".into(), JsonValue::Array(enum_vals));
    field_semantics(service, path, capnp_type).insert_fields(&mut map);
    JsonValue::Object(map)
}

fn flatten_struct(
    service: &str,
    schema: StructSchema,
    prefix: &str,
    active_schemas: &mut HashSet<u64>,
) -> Vec<JsonValue> {
    let schema_id = schema.get_proto().get_id();
    if !active_schemas.insert(schema_id) {
        return vec![field_row(service, prefix, "recursive-struct", Vec::new())];
    }
    let mut rows = Vec::new();
    if let Ok(fields) = schema.get_fields() {
        let mut sorted: Vec<Field> = fields.iter().collect();
        sorted.sort_by_key(|field| field.get_proto().get_code_order());
        if sorted.is_empty() {
            active_schemas.remove(&schema_id);
            return vec![field_row(service, prefix, "marker", Vec::new())];
        }
        for field in sorted {
            let name = field
                .get_proto()
                .get_name()
                .ok()
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}.{name}")
            };
            let is_group = matches!(field.get_proto().which(), Ok(schema_field::Group(_)));
            match field.get_type().which() {
                TypeVariant::Struct(raw) => {
                    rows.extend(flatten_struct(
                        service,
                        StructSchema::new(raw),
                        &path,
                        active_schemas,
                    ));
                }
                TypeVariant::List(elem) => match elem.which() {
                    TypeVariant::Struct(raw) => {
                        let list_prefix = format!("{path}[]");
                        rows.extend(flatten_struct(
                            service,
                            StructSchema::new(raw),
                            &list_prefix,
                            active_schemas,
                        ));
                    }
                    other => {
                        let elem_kind = type_variant_name(&other);
                        rows.push(field_row(
                            service,
                            &format!("{path}[]"),
                            &format!("list<{elem_kind}>"),
                            Vec::new(),
                        ));
                    }
                },
                TypeVariant::Enum(raw) => {
                    rows.push(field_row(service, &path, "enum", enum_values(raw)));
                }
                other => {
                    let kind = if is_group {
                        "group"
                    } else {
                        type_variant_name(&other)
                    };
                    rows.push(field_row(service, &path, kind, Vec::new()));
                }
            }
        }
    }
    active_schemas.remove(&schema_id);
    rows
}

fn event_struct_schema() -> StructSchema {
    let message = capnp::message::Builder::new_default();
    let root: event::Reader<'_> = message
        .get_root_as_reader()
        .expect("default Event message has root");
    let dynamic_value::Reader::Struct(root) = root.into() else {
        unreachable!("Event is a Cap'n Proto struct");
    };
    root.get_schema()
}

pub fn current_schema_catalog() -> &'static [ServiceEntry] {
    static CATALOG: OnceLock<Vec<ServiceEntry>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let schema = event_struct_schema();
        let mut union_names = HashSet::new();
        if let Ok(union_fields) = schema.get_union_fields() {
            for field in union_fields.iter() {
                if let Ok(name) = field.get_proto().get_name() {
                    if let Ok(text) = name.to_str() {
                        union_names.insert(text.to_owned());
                    }
                }
            }
        }
        let mut sorted_fields: Vec<Field> = schema
            .get_fields()
            .map(|fields| fields.iter().collect())
            .unwrap_or_default();
        sorted_fields.sort_by_key(|field| field.get_proto().get_code_order());

        let mut entries = Vec::new();
        let mut existing = HashSet::new();

        for field in sorted_fields {
            let Ok(name_reader) = field.get_proto().get_name() else {
                continue;
            };
            let Ok(service) = name_reader.to_str() else {
                continue;
            };
            if !union_names.contains(service) {
                continue;
            }
            let fields = match field.get_type().which() {
                TypeVariant::Struct(raw) => flatten_struct(
                    service,
                    StructSchema::new(raw),
                    service,
                    &mut HashSet::new(),
                ),
                TypeVariant::List(elem) => match elem.which() {
                    TypeVariant::Struct(raw) => flatten_struct(
                        service,
                        StructSchema::new(raw),
                        &format!("{service}[]"),
                        &mut HashSet::new(),
                    ),
                    other => vec![field_row(
                        service,
                        &format!("{service}[]"),
                        &format!("list<{}>", type_variant_name(&other)),
                        Vec::new(),
                    )],
                },
                TypeVariant::Enum(raw) => {
                    vec![field_row(service, service, "enum", enum_values(raw))]
                }
                other => vec![field_row(
                    service,
                    service,
                    type_variant_name(&other),
                    Vec::new(),
                )],
            };
            let config = services::lookup(service);
            let semantics = service_semantics(service);
            let mut header = Map::new();
            header.insert("service".into(), json!(service));
            semantics.insert_fields(&mut header);
            header.insert("registered".into(), json!(config.is_some()));
            header.insert("shouldLog".into(), json!(config.map(|c| c.should_log)));
            header.insert(
                "nominalHz".into(),
                json!(config.map(|c| c.frequency).unwrap_or(0.0)),
            );
            header.insert(
                "qlogDecimation".into(),
                json!(config.and_then(|c| c.decimation)),
            );
            header.insert("schemaMissing".into(), json!(false));
            existing.insert(service.to_owned());
            entries.push(ServiceEntry {
                service: service.to_owned(),
                header,
                fields,
            });
        }

        for config in services::SERVICES {
            if existing.contains(config.name) {
                continue;
            }
            let semantics = service_semantics(config.name);
            let mut header = Map::new();
            header.insert("service".into(), json!(config.name));
            semantics.insert_fields(&mut header);
            header.insert("registered".into(), json!(true));
            header.insert("shouldLog".into(), json!(config.should_log));
            header.insert("nominalHz".into(), json!(config.frequency));
            header.insert("qlogDecimation".into(), json!(config.decimation));
            header.insert("schemaMissing".into(), json!(true));
            entries.push(ServiceEntry {
                service: config.name.to_owned(),
                header,
                fields: Vec::new(),
            });
        }

        entries
    })
}

pub fn schema_response(
    recorded_schema: &Map<String, JsonValue>,
    observed_services: &HashSet<String>,
    service_filter: &str,
    include_fields: bool,
) -> JsonValue {
    let recorded_commit = recorded_schema
        .get("gitCommit")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let current_commit = std::env::var("GIT_COMMIT").unwrap_or_default();
    let schema_status = if !recorded_commit.is_empty()
        && !current_commit.is_empty()
        && recorded_commit == current_commit
    {
        "exact-commit"
    } else if !recorded_commit.is_empty() {
        "current-reader-compatible-unverified"
    } else {
        "recorded-commit-unknown"
    };

    let mut services_out = Vec::new();
    let mut total_fields = 0usize;
    for entry in current_schema_catalog() {
        if !service_filter.is_empty() && entry.service != service_filter {
            continue;
        }
        let mut obj = entry.header.clone();
        let field_count = entry.fields.len();
        total_fields += field_count;
        obj.insert("fieldCount".into(), json!(field_count));
        obj.insert(
            "fields".into(),
            if include_fields || !service_filter.is_empty() {
                JsonValue::Array(entry.fields.clone())
            } else {
                JsonValue::Array(Vec::new())
            },
        );
        obj.insert(
            "observed".into(),
            json!(observed_services.contains(&entry.service)),
        );
        obj.insert("schemaStatus".into(), json!(schema_status));
        services_out.push(JsonValue::Object(obj));
    }

    let mut result = registry_versions();
    result.insert("registry".into(), registry_provenance());
    result.insert("groups".into(), group_definitions());
    result.insert("statisticsPolicies".into(), statistics_policy_definitions());
    result.insert(
        "recordedSchema".into(),
        JsonValue::Object(recorded_schema.clone()),
    );
    result.insert("currentSchemaCommit".into(), json!(current_commit));
    result.insert("serviceCount".into(), json!(services_out.len()));
    result.insert("fieldCount".into(), json!(total_fields));
    result.insert("services".into(), JsonValue::Array(services_out));
    JsonValue::Object(result)
}

pub fn field_definition(service: &str, path: &str) -> Option<JsonValue> {
    let entry = current_schema_catalog()
        .iter()
        .find(|item| item.service == service)?;
    entry
        .fields
        .iter()
        .find(|field| field.get("path").and_then(JsonValue::as_str) == Some(path))
        .cloned()
}

pub fn service_definition(service: &str) -> Option<&'static ServiceEntry> {
    current_schema_catalog()
        .iter()
        .find(|item| item.service == service)
}
