//! Tests of writing a struct by its schema. The bytes hold only the values, in the order of the
//! schema. A missing field and a field with a value of another type are written as the default value
//! of the schema type. In both cases the write must return false, as the chain's writer does. For a
//! complete struct it must return true. In an Array_Struct value every struct must be written, even
//! after one that fails. So the bytes hold as many structs as the count says.
//!
//! Some values are written with their type, for example the items of an Array_Dynamic field. No
//! schema is given for them. For such an Array_Struct value the chain writes the count, then the
//! struct schema of the value, then the structs. The struct schema is written even if it has no
//! fields and even for an empty array. The tests below check three cases: a struct schema without
//! fields, a struct schema with fields, and an empty array.

use phantasma_sdk::{
    CarbonReader, CarbonSerializable, CarbonWriter, PhantasmaError, VMDynamicStruct,
    VMDynamicVariable, VMNamedDynamicVariable, VMNamedVariableSchema, VMStructArray,
    VMStructSchema, VMType, VMValue,
};

fn stats_schema() -> VMStructSchema {
    VMStructSchema::new(vec![
        VMNamedVariableSchema::make("class", VMType::String),
        VMNamedVariableSchema::make("level", VMType::Int32),
    ])
}

fn class(value: &str) -> VMNamedDynamicVariable {
    VMNamedDynamicVariable::new("class", VMDynamicVariable::string(value))
}

fn level(value: i32) -> VMNamedDynamicVariable {
    VMNamedDynamicVariable::new("level", VMDynamicVariable::int32(value))
}

// Writes a struct with the given fields by the stats schema. Returns the result of the write and the
// bytes in hex.
fn write(fields: Vec<VMNamedDynamicVariable>) -> (bool, String) {
    let mut writer = CarbonWriter::new();
    let written = VMDynamicStruct { fields }
        .write_with_schema(&stats_schema(), &mut writer)
        .unwrap();
    (written, hex::encode(writer.bytes()))
}

#[test]
fn a_missing_field_is_written_as_the_default_and_reported() {
    assert_eq!(write(vec![level(3)]), (false, "00".to_owned() + "03000000"));
}

#[test]
fn a_value_of_another_type_is_written_as_the_default_and_reported() {
    let level_as_text = VMNamedDynamicVariable::new("level", VMDynamicVariable::string("3"));
    assert_eq!(
        write(vec![class("mage"), level_as_text]),
        (false, "6d61676500".to_owned() + "00000000")
    );
}

#[test]
fn a_complete_struct_is_reported_as_written() {
    assert_eq!(
        write(vec![class("mage"), level(3)]),
        (true, "6d61676500".to_owned() + "03000000")
    );
}

#[test]
fn every_struct_of_an_array_struct_value_is_written_after_one_fails() {
    let array = VMStructArray {
        schema: stats_schema(),
        structs: vec![
            VMDynamicStruct {
                fields: vec![level(3)],
            },
            VMDynamicStruct {
                fields: vec![class("mage"), level(3)],
            },
        ],
    };
    let value = VMDynamicVariable::new(VMType::ArrayStruct, VMValue::ArrayStruct(array));
    let mut writer = CarbonWriter::new();

    let written = value
        .write_static(VMType::ArrayStruct, Some(&stats_schema()), &mut writer)
        .unwrap();

    assert!(!written);
    assert_eq!(
        hex::encode(writer.bytes()),
        "02000000".to_owned() + "00" + "03000000" + "6d61676500" + "03000000"
    );
}

// A value whose data has another form than its type is written as the default value of the type,
// and the write reports it. Here an Array_Dynamic value holds strings, and the default is the empty
// Array_Dynamic. Written with its type, as the fields of a metadata update are, such a value is
// refused, because nothing would read the report.
#[test]
fn data_of_another_form_than_its_type_is_reported_and_refused_with_its_type() {
    let tags = VMDynamicVariable::new(
        VMType::ArrayDynamic,
        VMValue::ArrayString(vec!["a".to_owned()]),
    );
    let mut writer = CarbonWriter::new();
    let written = tags
        .write_static(VMType::ArrayDynamic, None, &mut writer)
        .unwrap();
    assert!(!written);
    assert_eq!(hex::encode(writer.bytes()), "00000000");

    let mut writer = CarbonWriter::new();
    match tags.write_carbon(&mut writer) {
        Err(PhantasmaError::Serialization(message)) => assert_eq!(
            message,
            "a value of type Array_Dynamic holds data of another form"
        ),
        other => panic!("written as {other:?}"),
    }
}

fn id_struct(id: i64) -> VMDynamicStruct {
    VMDynamicStruct::new(vec![VMNamedDynamicVariable::new(
        "id",
        VMDynamicVariable::int64(id),
    )])
}

fn array_struct(schema: VMStructSchema, structs: Vec<VMDynamicStruct>) -> VMDynamicVariable {
    VMDynamicVariable::new(
        VMType::ArrayStruct,
        VMValue::ArrayStruct(VMStructArray { schema, structs }),
    )
}

// Writes the value with its type and returns the bytes in hex.
fn write_with_type(value: &VMDynamicVariable) -> String {
    let mut writer = CarbonWriter::new();
    value.write_carbon(&mut writer).unwrap();
    hex::encode(writer.bytes())
}

// Reads a value with its type from hex. Fails the test if any byte is left unread.
fn read_with_type(hex: &str) -> VMDynamicVariable {
    let bytes = hex::decode(hex).unwrap();
    let mut reader = CarbonReader::new(&bytes);
    let value = VMDynamicVariable::read_carbon(&mut reader).unwrap();
    reader.assert_eof().unwrap();
    value
}

// Returns an Array_Struct value whose struct schema has no fields, and its bytes: the type, the
// count, an empty struct schema, then each struct with its field count, the name `id`, and the value
// with its type.
fn self_describing() -> (VMDynamicVariable, String) {
    let value = array_struct(VMStructSchema::default(), vec![id_struct(1), id_struct(2)]);
    let bytes = "05".to_owned()
        + "02000000"
        + "0000000000"
        + "01000000026964"
        + "0c0100000000000000"
        + "01000000026964"
        + "0c0200000000000000";
    (value, bytes)
}

#[test]
fn an_array_struct_value_whose_schema_has_no_fields_is_written_with_self_describing_structs() {
    let (value, expected) = self_describing();
    assert_eq!(write_with_type(&value), expected);
}

#[test]
fn self_describing_structs_of_an_array_struct_value_are_read_back() {
    let (value, bytes) = self_describing();
    assert_eq!(read_with_type(&bytes), value);
}

#[test]
fn an_array_struct_value_whose_schema_has_fields_has_its_structs_written_by_it() {
    let schema = VMStructSchema::new(vec![VMNamedVariableSchema::make("id", VMType::Int64)]);
    let value = array_struct(schema, vec![id_struct(1), id_struct(2)]);
    // The bytes hold the type, the count, the struct schema with the field `id`, then only the
    // values.
    let expected = "05".to_owned()
        + "02000000"
        + "01000000026964"
        + "0c00"
        + "0100000000000000"
        + "0200000000000000";

    assert_eq!(write_with_type(&value), expected);
    assert_eq!(read_with_type(&expected), value);
}

#[test]
fn an_empty_array_struct_value_is_written_with_its_struct_schema() {
    let value = array_struct(VMStructSchema::default(), Vec::new());
    let expected = "05".to_owned() + "00000000" + "0000000000";

    assert_eq!(write_with_type(&value), expected);
    assert_eq!(read_with_type(&expected), value);
}
