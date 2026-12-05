{{- define "wamn-platform.natsMembers" -}}
{{- $cluster := .Values.nats.config.cluster -}}
{{- if $cluster.enabled -}}
{{- $cluster.replicas -}}
{{- else -}}
1
{{- end -}}
{{- end -}}
