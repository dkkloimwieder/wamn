{{- define "wamn-platform.objectStoreServiceName" -}}
wamn-object-store
{{- end -}}

{{- define "wamn-platform.objectStoreServicePort" -}}
9000
{{- end -}}

{{- define "wamn-platform.objectStoreOrigin" -}}
{{- printf "http://%s.platform.svc.cluster.local:%s" (include "wamn-platform.objectStoreServiceName" .) (include "wamn-platform.objectStoreServicePort" .) -}}
{{- end -}}
