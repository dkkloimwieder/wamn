# Connection diagnostics part 1: report (branch connection-diagnostics, head 790c2f594)

Synthetic sample events (made-up values, from the task c report):

```json
{"schema_version":1,"event_id":"019b0000-0000-7000-8000-000000000001","time":"2026-12-16T12:00:00.000000Z","service":"host","origin":"native","message":"connection call","severity":"warn","audience":"application","org":"acme","env":"dev","project":"shop","app":"sales","component":"orders","connection_id":"00000000-0000-4000-8000-000000000001","response_body":"missing","fields_json":"{\"direction\":\"outbound\",\"requirement\":\"web\",\"method\":\"GET\",\"duration_ms\":3,\"outcome\":\"responded\",\"request_headers\":[],\"request_body_disposition\":\"none\",\"response_body_disposition\":\"present\",\"target\":\"https://example.org/orders\",\"policy\":\"resolved\",\"integration_type\":\"http\",\"status\":404,\"response_headers\":[],\"response_body_size\":7}"}
{"schema_version":1,"event_id":"019b0000-0000-7000-8000-000000000002","time":"2026-12-16T12:00:00.000000Z","service":"host","origin":"native","message":"connection call","severity":"critical","audience":"application","org":"acme","env":"dev","project":"shop","app":"sales","component":"orders","fields_json":"{\"direction\":\"outbound\",\"requirement\":\"web\",\"method\":\"GET\",\"duration_ms\":3,\"outcome\":\"unbound\",\"request_headers\":[],\"request_body_disposition\":\"none\",\"response_body_disposition\":\"none\",\"target\":\"/orders\",\"policy\":\"unresolved\"}"}
```
