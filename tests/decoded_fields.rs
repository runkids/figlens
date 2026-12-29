//! The field map of a decoded object behaves like the `HashMap` it replaced.

use kiwi_schema::{Def, DefKind, Field, Fields, Schema, TYPE_UINT, Value};

fn field(name: &str, value: u32) -> Field {
    Field {
        name: name.into(),
        type_id: TYPE_UINT,
        is_array: false,
        value,
    }
}

fn schema(kind: DefKind) -> Schema {
    let fields = vec![field("size", 1), field("color", 2), field("name", 3)];
    Schema::new(vec![Def::new("Shape".into(), kind, fields)])
}

#[test]
fn a_repeated_field_keeps_its_last_value() {
    let schema = schema(DefKind::Message);
    let bytes = [1, 10, 2, 20, 1, 11, 2, 21, 1, 12, 0];
    let shape = Value::decode(&schema, 0, &bytes).unwrap();
    let expected = Fields::from([("color", Value::UInt(21)), ("size", Value::UInt(12))]);
    assert_eq!(shape, Value::Object("Shape", expected));
}

#[test]
fn fields_after_a_repeated_one_are_kept() {
    let schema = schema(DefKind::Message);
    let value = Value::decode(&schema, 0, &[1, 10, 1, 11, 2, 20, 0]).unwrap();
    assert_eq!(value.get("size"), Some(&Value::UInt(11)));
    assert_eq!(value.get("color"), Some(&Value::UInt(20)));
}

#[test]
fn collecting_keeps_the_last_value_of_a_repeated_name() {
    let names = ["a", "b"].into_iter().cycle();
    let fields: Fields = names.zip((0..100).map(Value::UInt)).collect();
    assert!(fields == Fields::from([("a", Value::UInt(98)), ("b", Value::UInt(99))]));
}

#[test]
fn every_field_is_found_by_name_and_an_absent_one_is_not() {
    let schema = schema(DefKind::Message);
    let shape = Value::decode(&schema, 0, &[3, 30, 1, 10, 0]).unwrap();
    assert_eq!(shape.get("size"), Some(&Value::UInt(10)));
    assert_eq!(shape.get("name"), Some(&Value::UInt(30)));
    assert_eq!(shape.get("color"), None);
}

#[test]
fn a_struct_is_encoded_in_the_order_of_its_schema() {
    let schema = schema(DefKind::Struct);
    let bytes = [10, 20, 30];
    let shape = Value::decode(&schema, 0, &bytes).unwrap();
    assert_eq!(shape.encode(&schema), bytes);
}

#[test]
fn equality_ignores_the_order_of_insertion() {
    let mut one = Fields::from([("b", Value::UInt(2)), ("a", Value::UInt(1))]);
    let mut two = Fields::new();
    two.insert("a", Value::UInt(1));
    two.insert("b", Value::UInt(2));
    assert!(one == two);
    assert_eq!(one.insert("a", Value::UInt(3)), Some(Value::UInt(1)));
    assert!(one != two);
    assert_eq!(two.remove("b"), Some(Value::UInt(2)));
    assert_eq!(two.keys().collect::<Vec<_>>(), [&"a"]);
}

/// A decoded design is mostly these two sizes, so a change here multiplies its memory.
#[test]
fn a_value_stays_small() {
    assert_eq!(std::mem::size_of::<Value>(), 40);
    assert_eq!(std::mem::size_of::<Fields>(), 24);
}
