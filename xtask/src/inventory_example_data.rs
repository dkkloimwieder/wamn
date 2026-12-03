//! Post-install example data for the inventory app.

use anyhow::{Context as _, bail, ensure};
use clap::Args as ClapArgs;
use hyper::Method;
use serde_json::{Value, json};
use url::{Host, Url};
use wamn_digest::canonical_json_sha256;
use wamn_http_client::HttpClient;
use wamn_routes::{read_query::encode_read_query, route_path};

const FACILITY_NUMBER: &str = "WH01";
const FIRST_ITEM_NUMBER: &str = "ITEM001";
const SECOND_ITEM_NUMBER: &str = "ITEM002";
const OPEN: &str = "/inventory/open";

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Application API base URL, including /<project>/<app>/api.
    #[arg(long)]
    app_url: String,
}

struct App<'a> {
    http: HttpClient,
    url: &'a str,
    token: &'a str,
}

pub(crate) async fn run(args: &Args) -> anyhow::Result<()> {
    let url = app_url(&args.app_url)?;
    let token = std::env::var("WAMN_TOKEN")
        .map_err(|_| anyhow::anyhow!("set WAMN_TOKEN to an access token for the inventory app"))?;
    ensure!(!token.trim().is_empty(), "WAMN_TOKEN is empty");
    let app = App {
        http: HttpClient::shared()?,
        url: url.as_str().trim_end_matches('/'),
        token: &token,
    };

    let facility_status = app.lookup_id("facility_status", "active").await?;
    let location_status = app.lookup_id("location_status", "active").await?;
    let location_type = app.lookup_id("location_type", "storage").await?;
    let item_status = app.lookup_id("item_status", "active").await?;
    let inventory_item = app.lookup_id("item_type", "inventory").await?;
    let assembly_item = app.lookup_id("item_type", "assembly").await?;
    let revision_status = app.lookup_id("item_revision_status", "active").await?;
    let unit = app.lookup("unit_of_measure", "EA").await?;
    let inventory_type = app.lookup_id("inventory_type", "stock").await?;
    let inventory_status = app.lookup_id("inventory_status", "active").await?;
    let reason = app.lookup_id("inv_trx_reason", "opening_balance").await?;

    let facility = app
        .create("facility", &[FACILITY_NUMBER], json!({
            "number": FACILITY_NUMBER, "name": "Main Warehouse", "status_id": facility_status,
        }))
        .await
        .context("load example facility WH01")?;
    let location = |number| json!({
        "facility_id": facility, "number": number,
        "status_id": location_status, "type_id": location_type,
    });
    let a01 = app.create("location", &[FACILITY_NUMBER, "A01"], location("A01")).await?;
    app.create("location", &[FACILITY_NUMBER, "A02"], location("A02")).await?;
    let b01 = app.create("location", &[FACILITY_NUMBER, "B01"], location("B01")).await?;

    let item = |number, name, item_type| json!({
        "number": number, "name": name, "type_id": item_type, "status_id": item_status,
        "stock_uom_id": unit["id"], "uom_type_id": unit["uom_type_id"],
    });
    let first = app
        .create("item", &[FIRST_ITEM_NUMBER], item(FIRST_ITEM_NUMBER, "Inventory item", inventory_item))
        .await?;
    let second = app
        .create("item", &[SECOND_ITEM_NUMBER], item(SECOND_ITEM_NUMBER, "Assembly item", assembly_item))
        .await?;
    let revision = app
        .create("item_revision", &[FIRST_ITEM_NUMBER, "A"], json!({
            "item_id": first, "revision": "A", "status_id": revision_status,
        }))
        .await?;

    let line = |item_id, item_revision_id, location_id, quantity| json!({
        "item_id": item_id, "item_revision_id": item_revision_id, "location_id": location_id,
        "type_id": inventory_type, "status_id": inventory_status, "quantity": quantity,
    });
    let request_id = example_request_id(app.url, OPEN, &[FACILITY_NUMBER, "opening_balance"]);
    let opening = json!({
        "request_id": request_id,
        "value": {
            "idempotency_key": request_id, "reason_id": reason, "memo": null,
            "occurred_at": "2026-12-03T00:00:00Z",
            "line": [line(first, revision, a01, "10"), line(second, Value::Null, b01, "5")],
        },
    });
    let opened = app.call(Method::POST, OPEN, Some(opening)).await?;
    let transaction = opened["transaction_number"].as_str().context("opening transaction number")?;
    let inventory = opened["inventory"].as_array().context("opening stock result")?;
    let numbers = inventory
        .iter()
        .map(|row| row["id"].as_str().context("inventory number"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    println!("Posted transaction {transaction} for inventory {}", numbers.join(", "));
    Ok(())
}

fn example_request_id(url: &str, path: &str, record: &[&str]) -> String {
    let identity = json!(["wamn-inventory-example-data", url, path, record]);
    let hash = canonical_json_sha256(&identity);
    let bytes = *hash.as_bytes().first_chunk::<16>().expect("SHA-256 has 32 bytes");
    uuid::Builder::from_custom_bytes(bytes).into_uuid().to_string()
}

fn app_url(input: &str) -> anyhow::Result<Url> {
    let url = Url::parse(input).context("parse --app-url")?;
    ensure!(
        url.path().trim_end_matches('/').ends_with("/api")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "--app-url must name an application API base"
    );
    // The local kind ingress serves CLI calls on HTTP under wamn.localhost.
    let local = match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(domain)) => {
            let domain = domain.strip_suffix('.').unwrap_or(domain);
            domain == "localhost" || domain.ends_with(".localhost")
        }
        None => false,
    };
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "--app-url requires HTTPS outside loopback and localhost"
    );
    Ok(url)
}

impl App<'_> {
    async fn lookup_id(&self, model: &str, code: &str) -> anyhow::Result<Value> {
        let mut row = self.lookup(model, code).await?;
        let id = row["id"].take();
        ensure!(!id.is_null(), "{model} {code} has no ID");
        Ok(id)
    }

    async fn lookup(&self, model: &str, code: &str) -> anyhow::Result<Value> {
        let route = route_path("", model, "query");
        let mut path = route.clone();
        loop {
            let mut page = self.call(Method::GET, &path, None).await?;
            let rows = page["item"]
                .as_array_mut()
                .with_context(|| format!("read {model} rows"))?;
            if let Some(row) = rows.iter_mut().find(|row| row["code"] == code) {
                return Ok(row.take());
            }
            let Some(cursor) = page["next_cursor"].as_str() else {
                bail!("{model} has no entry for {code}");
            };
            let query = encode_read_query(&serde_json::Map::from_iter([("cursor".into(), json!(cursor))]));
            path = format!("{route}?{query}");
        }
    }

    async fn create(&self, model: &str, record: &[&str], mut fields: Value) -> anyhow::Result<Value> {
        let route = route_path("", model, "create");
        let id = example_request_id(self.url, &route, record);
        fields["request_id"] = json!(id);
        fields["idempotency_key"] = json!(id);
        fields["id"] = json!(id);
        let mut row = self.call(Method::POST, &route, Some(fields)).await?;
        ensure!(row["id"].is_string(), "{route} did not return an ID");
        Ok(row["id"].take())
    }

    async fn call(&self, method: Method, path: &str, input: Option<Value>) -> anyhow::Result<Value> {
        let route = path.split('?').next().unwrap_or(path);
        let request = self.http.request(method, format!("{}{path}", self.url)).bearer_auth(self.token);
        let request = match input {
            Some(input) => request.json(&[input]),
            None => request,
        };
        let mut response = request.send().await.with_context(|| format!("call {route}"))?;
        let status = response.status();
        ensure!(status.is_success(), "{route} returned HTTP {status}");

        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.with_context(|| format!("read {route} response"))? {
            ensure!(body.len() + chunk.len() <= 1024 * 1024, "{route} response exceeds 1 MiB");
            body.extend_from_slice(&chunk);
        }
        let [mut answer]: [Value; 1] = serde_json::from_slice(&body)
            .map_err(|_| anyhow::anyhow!("{route} did not return one response element"))?;
        if answer["error"]["code"] == "unique_violation" {
            bail!("{route} refused a duplicate value");
        }
        answer.as_object_mut().and_then(|answer| answer.remove("value"))
            .with_context(|| format!("{route} refused the request or returned no value"))
    }
}

#[cfg(test)]
mod tests {
    use super::{app_url, example_request_id};

    #[test]
    fn example_request_ids_are_stable_and_scoped_to_target_route_and_record() {
        let url = "https://stock.example/project/stock/api";
        let path = "/location/create";
        let record = ["WH01", "A01"];
        let first = example_request_id(url, path, &record);
        assert_eq!(first, example_request_id(url, path, &record));
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        assert_ne!(first, example_request_id("https://other.example/project/stock/api", path, &record));
        assert_ne!(first, example_request_id(url, "/other/create", &record));
        assert_ne!(first, example_request_id(url, path, &["WH01", "A02"]));
    }

    #[test]
    fn app_url_allows_http_only_for_local_hosts() {
        for (origin, allowed) in [
            ("https://stock.example", true),
            ("http://stock.example", false),
            ("http://dev.org.wamn.localhost", true),
            ("http://localhost", true),
            ("http://localhost.example", false),
            ("http://127.0.0.1:8080", true),
            ("http://192.0.2.1", false),
            ("http://[::1]", true),
            ("http://[2001:db8::1]", false),
        ] {
            assert_eq!(app_url(&format!("{origin}/project/stock/api")).is_ok(), allowed, "{origin}");
        }
    }
}
