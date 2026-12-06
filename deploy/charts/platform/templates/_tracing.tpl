{{- define "wamn-platform.traceEndpoint" -}}
http://otel-collector.platform.svc.cluster.local:4317
{{- end -}}

{{- define "wamn-platform.traceSampler" -}}
parentbased_traceidratio
{{- end -}}
