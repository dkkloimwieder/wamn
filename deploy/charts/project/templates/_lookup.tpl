{{- define "project.lookup" -}}
{{- lookup (index . 1) (index . 2) (index . 3) (index . 4) | toJson -}}
{{- end -}}
