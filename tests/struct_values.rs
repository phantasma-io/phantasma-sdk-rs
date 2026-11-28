//! Tests of writing a struct by its schema. The bytes hold only the values, in the order of the
//! schema. A missing field and a field with a value of another type are written as the default value
//! of the schema type. In both cases the write must return false, as the chain's writer does. For a
//! complete struct it must return true. In an Array_Struct value every struct must be written, even
//! after one that fails. So the bytes hold as many structs as the count says.

use phantasma_sdk::{
    CarbonWriter, VMDynamicStruct, VMDynamicVariable, VMNamedDynamicVariable,
    VMNamedVariableSchema, VMStructArray, VMStructSchema, VMType, VMValue,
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
