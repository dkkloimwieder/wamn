use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::{Client, header::CONTENT_TYPE};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::timeout};
use uuid::Uuid;

struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn fixed_answers_and_access_log() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let token = Uuid::new_v4().to_string();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(wamn_http_responder::serve(
        listener,
        token.clone(),
        Log(Arc::clone(&log)),
    ));
    let client = Client::new();
    let part = format!("{base}/part/A42");
    for request in [
        client.get(&part),
        client
            .put(format!("{base}/other"))
            .bearer_auth(Uuid::new_v4()),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status(), 401);
        assert!(response.bytes().await?.is_empty());
    }

    let get = |path: &str| client.get(format!("{base}{path}")).bearer_auth(&token);
    let put = || client.put(&part).bearer_auth(&token);
    for (request, expected) in [
        (
            get("/part/A42?ignored=yes"),
            json!({"number":"A42","name":"Part A42"}),
        ),
        (
            put()
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .body("{}"),
            json!({"number":"A42","stored":false}),
        ),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await?)?,
            expected
        );
    }
    for (request, status) in [
        (get("/part/missing"), 404),
        (get("/part/fail"), 500),
        (put().body("{}"), 400),
        (
            put().header(CONTENT_TYPE, "application/json").body("{"),
            400,
        ),
        (put().header(CONTENT_TYPE, "application/json"), 400),
        (get("/part/A42/extra"), 404),
        (client.post(&part).bearer_auth(&token), 404),
    ] {
        assert_eq!(request.send().await?.status(), status);
    }

    assert!(
        timeout(Duration::from_millis(250), get("/part/slow").send())
            .await
            .is_err()
    );
    server.abort();
    let bytes = log.lock().unwrap();
    let lines = std::str::from_utf8(&bytes)?;
    assert!(!lines.contains(&token));
    assert_eq!(
        lines,
        "GET /part/A42 401
PUT /other 401
GET /part/A42 200
PUT /part/A42 200
GET /part/missing 404
GET /part/fail 500
PUT /part/A42 400
PUT /part/A42 400
PUT /part/A42 400
GET /part/A42/extra 404
POST /part/A42 404
GET /part/slow 200
"
    );
    Ok(())
}
