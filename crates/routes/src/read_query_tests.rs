use super::read_query::{decode_read_query, encode_read_query};
use serde_json::{Value, json};

#[test]
fn every_vector_encodes_and_decodes_its_request_element() {
    let vectors: Vec<Value> = serde_json::from_str(include_str!("../read-query-vectors.json"))
        .expect("read-query vectors are JSON");
    for vector in vectors {
        let item = vector["item"]
            .as_object()
            .expect("a request element is an object");
        let query = vector["query"].as_str().expect("a vector query is text");
        assert_eq!(encode_read_query(item), query);
        assert_eq!(
            &decode_read_query(query).expect("a vector query parses"),
            item
        );
    }
}

#[test]
fn read_parameters_accept_order_and_escaping_variants() {
    let expected = json!({"a": [1, 2], "b": "a b"});
    for query in ["b=%22a+b%22&a=%5b1%2c2%5d", "a=[1,2]&b=%22a%20b%22"] {
        assert_eq!(Value::Object(decode_read_query(query).unwrap()), expected);
    }
    assert!(decode_read_query("a=invalid").is_err());
}
