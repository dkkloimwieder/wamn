{{- define "wamn-platform.systemDatabase" -}}
{{- $instances := int ((.Values.systemDatabase | default dict).instances | default 1) -}}
{{- if eq $instances 2 -}}
{{- fail "systemDatabase.instances: use 1, or use 3 or more." -}}
{{- end -}}
{{- $namespace := "platform" -}}
{{- $cluster := "wamn-pg" -}}
{{- $name := "wamn_system" -}}
{{- /* Identity settings and CloudNativePG use this login. */ -}}
{{- $identityRole := dict "name" "wamn_identity_issuer_login" "login" true "inherit" true "inRoles" (list "wamn_identity_issuer") "disablePassword" true -}}
{{- $sqlName := required "Set systemSqlName." .Values.systemSqlName -}}
{{- dict "instances" $instances "replicated" (ge $instances 3)
         "namespace" $namespace "sqlName" $sqlName "cluster" $cluster "name" $name "host" (printf "%s-rw.%s.svc.cluster.local" $cluster $namespace) "port" 5432 "credentialRoot" "/etc/wamn/db" "signingCa" (printf "%s-signing-ca" $cluster) "serverTls" (printf "%s-server-tls" $cluster) "adminTlsSecret" (printf "%s-postgres-tls" $cluster) "identityTlsSecret" "wamn-identity-db-tls" "identityRole" $identityRole | toJson -}}
{{- end -}}

{{- define "wamn-platform.sqlComponents" -}}
{{- $org := required "Set orgSqlAccount." .Values.orgSqlAccount -}}
{{- $env := required "Set envSqlComponent." .Values.envSqlComponent -}}
{{- printf "[%s, %s, %s]" .Values.systemSqlName $org $env -}}
{{- end -}}

{{- define "wamn-platform.systemDatabasePoolers" -}}
{{- $system := include "wamn-platform.systemDatabase" . | fromJson -}}
{{- $names := dict "control" (printf "%s-control" $system.cluster)
                   "apply" (printf "%s-apply" $system.cluster)
                   "applyTransaction" (printf "%s-apply-transaction" $system.cluster) -}}
{{- dict "names" $names "authRole" "wamn_pooler_auth" "authSecret" "wamn-pg-pooler-auth-tls" | toJson -}}
{{- end -}}

{{- define "wamn-platform.postgresImage" -}}
{{- .Values.postgres.image | default (.Files.Get "postgres-image" | trim) -}}
{{- end -}}
