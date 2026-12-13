{{- define "org.apex" -}}
{{- printf "%s.%s" .Values.org (required "Set base to the platform domain." .Values.base) -}}
{{- end -}}

{{- define "org.controlHost" -}}
{{- printf "mgmt.%s" (include "org.apex" .) -}}
{{- end -}}

{{- define "org.controlLoginSecret" -}}
{{- required "Set controlLoginSecret." .Values.controlLoginSecret -}}
{{- end -}}
