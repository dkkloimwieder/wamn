use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use wamn_authentication::identity_error::IdentityRefusal;
use wamn_digest::canonical_json_bytes;
use wamn_routes::HostRouteSet;

use crate::control_route::page_order;

use super::{ListPage, Order};

fn binding() -> Value {
    json!({"principal": "00000000-0000-0000-0000-000000000001", "org": "acme", "project": null})
}

#[test]
fn control_lists_first_next_last_and_unpaged() {
    let control = HostRouteSet::Control;
    let openapi = control.openapi();
    let routes = control.attachments().filter_map(|(_, attachment)| {
        let path = attachment.definition["route"]["path"].as_str()?;
        let method = attachment.method().to_ascii_lowercase();
        let parameters = openapi["paths"][path][method]["parameters"].as_array()?;
        parameters
            .iter()
            .any(|parameter| matches!(parameter["name"].as_str(), Some("limit" | "cursor")))
            .then_some(attachment)
    });
    for attachment in routes {
        let operation = attachment.operation.as_str();
        let order = page_order(attachment.route.operation);
        let keys = match order {
            Order::Project | Order::Env => vec![json!(["a"]), json!(["b"]), json!(["c"])],
            Order::Principal => vec![
                json!(["a", "00000000-0000-0000-0000-000000000001"]),
                json!(["b", "00000000-0000-0000-0000-000000000002"]),
                json!(["c", "00000000-0000-0000-0000-000000000003"]),
            ],
        };
        let first = ListPage::new(Some(1), None, operation, binding(), order).unwrap();
        assert_eq!(first.read_limit(), Some(2));
        assert_eq!(first.after(0), None);
        let (rows, next_cursor, total) = first.answer(keys[..2].to_vec(), Clone::clone);
        assert_eq!(rows, keys[0..1]);
        assert_eq!(total, None);
        let next =
            ListPage::new(Some(1), next_cursor.as_deref(), operation, binding(), order).unwrap();
        assert_eq!(next.after(0), Some("a"));
        let (rows, next_cursor, _) = next.answer(keys[1..].to_vec(), Clone::clone);
        assert_eq!(rows, keys[1..2]);
        let last =
            ListPage::new(None, next_cursor.as_deref(), operation, binding(), order).unwrap();
        assert_eq!(last.read_limit(), Some(101));
        assert_eq!(last.after(0), Some("b"));
        let (_, next_cursor, total) = last.answer(vec![keys[2].clone()], Clone::clone);
        assert_eq!(next_cursor, None);
        assert_eq!(total, None); // A suffix does not establish the full count.
        let all = ListPage::new(None, None, operation, binding(), order).unwrap();
        assert_eq!(all.read_limit(), None);
        let (rows, _, total) = all.answer((0..101).collect::<Vec<_>>(), |row| json!([row]));
        assert_eq!(rows.len(), 101);
        assert_eq!(total, Some(101));
        let (rows, next_cursor, total) = all.answer(keys.clone(), Clone::clone);
        assert_eq!(rows, keys);
        assert_eq!(total, Some(3));
        assert_eq!(next_cursor, None);
        let first = ListPage::new(Some(3), None, operation, binding(), order).unwrap();
        assert_eq!(first.answer(keys, Clone::clone).2, Some(3));
        assert_eq!(first.answer(Vec::<Value>::new(), Clone::clone).2, Some(0));
    }
}

#[test]
fn refuses_bad_limits_and_cursors() {
    let parse = |limit, cursor: Option<&str>| {
        ListPage::new(limit, cursor, "project.list", binding(), Order::Project)
    };
    for limit in [0, -1, 101] {
        assert_eq!(
            parse(Some(limit), None).unwrap_err().refusal(),
            Some(IdentityRefusal::Invalid("limit"))
        );
    }
    for cursor in ["", "???"] {
        assert_eq!(
            parse(None, Some(cursor)).unwrap_err().refusal(),
            Some(IdentityRefusal::Invalid("cursor"))
        );
    }
    let (_, next_cursor, _) = parse(Some(1), None)
        .unwrap()
        .answer(vec!["a", "b"], |key| json!([key]));
    let encoded = next_cursor.as_deref().unwrap();
    let bytes = URL_SAFE_NO_PAD.decode(encoded).unwrap();
    let original: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(bytes, canonical_json_bytes(&original));
    for (field, value) in [
        ("v", json!(1)),
        ("operation", json!("control.mine")),
        ("binding", json!({})),
        ("order", json!("Env")),
        ("key", json!([1])),
        ("key", json!([])),
        ("extra", json!(true)),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        let cursor = URL_SAFE_NO_PAD.encode(canonical_json_bytes(&changed));
        assert_eq!(
            parse(None, Some(&cursor)).unwrap_err().refusal(),
            Some(IdentityRefusal::Invalid("cursor"))
        );
    }
    for cursor in [
        format!("{encoded}="),
        URL_SAFE_NO_PAD.encode(serde_json::to_string_pretty(&original).unwrap()),
    ] {
        assert!(parse(None, Some(&cursor)).is_err());
    }
    assert!(
        ListPage::new(
            None,
            Some(encoded),
            "project.list",
            json!({"principal":"other", "org":"acme", "project":null}),
            Order::Project
        )
        .is_err()
    );
}
