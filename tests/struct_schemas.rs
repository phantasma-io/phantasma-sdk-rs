//! Tests of reading a struct schema. A struct schema must not hold a Struct or Array_Struct field
//! whose struct schema has no fields, at any depth and also with DynamicExtras, as the chain
//! requires. A struct read by a struct schema without fields and without DynamicExtras takes no
//! input bytes. A field whose struct schema has fields reads, and so does a struct schema without
//! fields that is not a field.

use phantasma_sdk::{
    CarbonReader, CarbonSerializable, CarbonWriter, PhantasmaError, VMNamedVariableSchema,
    VMStructFlags, VMStructSchema, VMType,
};

fn no_fields() -> VMStructSchema {
    VMStructSchema::default()
}

fn extras_only() -> VMStructSchema {
    VMStructSchema {
        fields: Vec::new(),
        flags: VMStructFlags::DYNAMIC_EXTRAS,
    }
}

fn with_id() -> VMStructSchema {
    VMStructSchema::new(vec![VMNamedVariableSchema::make("id", VMType::Int64)])
}

// Returns a struct schema with one field `s` of the given type, whose struct schema is `struct_def`.
fn holding(vm_type: VMType, struct_def: VMStructSchema) -> VMStructSchema {
    VMStructSchema::new(vec![VMNamedVariableSchema::make_with_struct(
        "s", vm_type, struct_def,
    )])
}

// Writes `schema` and reads it back. A schema that reads must take every byte.
fn read_back(schema: &VMStructSchema) -> Result<VMStructSchema, PhantasmaError> {
    let mut writer = CarbonWriter::new();
    schema.write_carbon(&mut writer).unwrap();
    let bytes = writer.bytes().to_vec();
    let mut reader = CarbonReader::new(&bytes);
    let read = VMStructSchema::read_carbon(&mut reader)?;
    reader.assert_eof().unwrap();
    Ok(read)
}

#[test]
fn a_struct_field_without_fields_is_refused() {
    let cases = [
        (
            "a Struct field without fields",
            holding(VMType::Struct, no_fields()),
            "Struct",
        ),
        (
            "an Array_Struct field without fields",
            holding(VMType::ArrayStruct, no_fields()),
            "Array_Struct",
        ),
        (
            "a Struct field with only extra fields",
            holding(VMType::Struct, extras_only()),
            "Struct",
        ),
        (
            "an Array_Struct field with only extra fields",
            holding(VMType::ArrayStruct, extras_only()),
            "Array_Struct",
        ),
        (
            "an Array_Struct field without fields inside a Struct field",
            holding(VMType::Struct, holding(VMType::ArrayStruct, no_fields())),
            "Array_Struct",
        ),
    ];
    for (name, schema, type_name) in cases {
        match read_back(&schema) {
            Err(PhantasmaError::Serialization(message)) => assert_eq!(
                message,
                format!("{type_name} needs at least one field in its struct schema"),
                "{name}"
            ),
            other => panic!("{name}: read as {other:?}"),
        }
    }
}

#[test]
fn a_struct_field_with_fields_and_a_struct_schema_without_fields_are_read() {
    let cases = [
        (
            "a Struct field with fields",
            holding(VMType::Struct, with_id()),
        ),
        (
            "an Array_Struct field with fields",
            holding(VMType::ArrayStruct, with_id()),
        ),
        ("a struct schema without fields", no_fields()),
        ("a struct schema with only extra fields", extras_only()),
    ];
    for (name, schema) in cases {
        assert_eq!(read_back(&schema).expect(name), schema, "{name}");
    }
}
