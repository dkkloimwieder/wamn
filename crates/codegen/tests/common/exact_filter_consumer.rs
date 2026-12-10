extern crate self as wamn_guest;
extern crate wamn_guest as guest;

pub use guest::*;
use postgres_statements::SqlValue;

pub mod postgres_statements {
    pub use guest::postgres_statements::*;

    pub struct Connection;

    impl Connection {
        pub fn new() -> Self {
            Self
        }

        pub async fn query(
            &mut self,
            sql: &str,
            params: Vec<SqlValue>,
        ) -> Result<Rows, StatementError> {
            use crate::database_values::{columns_of, decode_row, guest_params};
            use tokio_postgres::types::ToSql;

            let client = connect().await;
            let statement = client.prepare(sql).await.expect("prepare generated query");
            // The host's encoding of each guest value.
            let params = guest_params(&params).collect::<Vec<_>>();
            let arguments = params
                .iter()
                .map(|param| param as &(dyn ToSql + Sync))
                .collect::<Vec<_>>();
            Ok(Rows {
                columns: columns_of(&statement),
                rows: client
                    .query(&statement, &arguments)
                    .await
                    .expect("run generated SQL")
                    .iter()
                    .map(|row| decode_row(row, None))
                    .collect::<Result<_, _>>()
                    .expect("decode query rows"),
            })
        }
    }

    /// Open a guest driver connection that verifies the test server.
    async fn connect() -> tokio_postgres::Client {
        use rustls::pki_types::{CertificateDer, pem::PemObject as _};

        let mut url =
            url::Url::parse(&std::env::var("DATABASE_URL").expect("read-only test database URL"))
                .expect("parse the test database URL");
        let root = url
            .query_pairs()
            .find_map(|(name, value)| (name == "sslrootcert").then(|| value.into_owned()))
            .expect("the test database URL names its root certificate");
        // tokio-postgres reads no root certificate parameter, and rustls verifies the host.
        url.set_query(Some("sslmode=require"));
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(root).expect("read the root certificate") {
            roots
                .add(cert.expect("parse the root certificate"))
                .expect("trust the root certificate");
        }
        let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let config: tokio_postgres::Config =
            url.as_str().parse().expect("read the test database URL");
        let (client, connection) = config
            .connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls))
            .await
            .expect("connect to test database");
        drop(tokio::spawn(connection));
        client
    }
}

mod generated {
    pub mod data {
        include!("generated/data/mod.rs");
    }
    include!("generated/component/mod.rs");
}

struct Component;
impl generated::filter_row::query::Action for Component {}

fn main() {
    use exports::fixture::filter_row::query::QueryRequest;
    use generated::filter_row::query::{default_handle, operation};
    use postgres_statements::Connection;

    let mut request = QueryRequest {
        flag: None,
        small_number: None,
        large_number: None,
        ratio: None,
        payload: None,
        amount: None,
        moment: None,
        reference: None,
        cursor: None,
        limit: None,
    };
    let field = std::env::args().nth(1).expect("filter field");
    match field.as_str() {
        "flag" => request.flag = Some(vec![true]),
        "small_number" => request.small_number = Some(vec![42]),
        "large_number" => request.large_number = Some(vec![9_007_199_254_740_993]),
        "ratio" => request.ratio = Some(vec![1.25, f64::NAN, f64::INFINITY, f64::NEG_INFINITY]),
        "payload" => request.payload = Some(vec![vec![0, 255]]),
        "amount" => request.amount = Some(vec!["0.123456789012345678901".to_owned()]),
        "moment" => request.moment = Some(vec!["2026-12-05T00:00:00Z".to_owned()]),
        "reference" => {
            request.reference = Some(vec!["00000000-0000-0000-0000-000000000003".to_owned()])
        }
        _ => panic!("missing typed input for {field}"),
    }
    let mut connection = Connection::new();
    let call = operation::run(Ok(request), &mut connection, default_handle);
    let page = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the native query runtime")
        .block_on(call)
        .expect("run the generated query");
    let ids = page
        .item
        .iter()
        .map(|row| row.id.as_str())
        .collect::<Vec<_>>();
    let expected: &[_] = if field == "ratio" {
        &[
            "00000000-0000-0000-0000-000000000001",
            "00000000-0000-0000-0000-000000000003",
        ]
    } else {
        &["00000000-0000-0000-0000-000000000001"]
    };
    assert_eq!(ids, expected, "exact filter on {field}");
}
