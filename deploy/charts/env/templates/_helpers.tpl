{{- define "env.namespace" -}}
{{- required "Set namespace." .Values.namespace -}}
{{- end -}}
{{- define "env.httpPort" -}}
{{- required "Set workloadNetwork.hostHttpPort." .Values.workloadNetwork.hostHttpPort -}}
{{- end -}}
