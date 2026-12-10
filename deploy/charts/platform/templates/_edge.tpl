{{- define "wamn-platform.edgeServiceName" -}}
wamn-edge
{{- end -}}

{{- define "wamn-platform.edgeServicePort" -}}
80
{{- end -}}

{{- define "wamn-platform.edgeContainerPort" -}}
8080
{{- end -}}

{{- define "wamn-platform.edgeHealthPort" -}}
8081
{{- end -}}

{{- define "wamn-platform.edgeHealthPath" -}}
/healthz
{{- end -}}
