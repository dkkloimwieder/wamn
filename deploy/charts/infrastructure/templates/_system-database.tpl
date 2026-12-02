{{- define "wamn-platform.systemDatabase" -}}
{{- $namespace := "platform" -}}
{{- $cluster := "wamn-pg" -}}
{{- $name := "wamn_system" -}}
{{- /* Use the same name as wamn_role::IDENTITY_ISSUER_LOGIN. */ -}}
{{- $identityRole := dict "name" "wamn_identity_issuer_login" "login" true "inherit" true "inRoles" (list "wamn_identity_issuer") "disablePassword" true -}}
{{- $sqlName := required "Set systemSqlName." .Values.systemSqlName -}}
{{- dict "namespace" $namespace "sqlName" $sqlName "cluster" $cluster "name" $name "host" (printf "%s-rw.%s.svc.cluster.local" $cluster $namespace) "port" 5432 "credentialRoot" "/etc/wamn/db" "signingCa" (printf "%s-signing-ca" $cluster) "serverTls" (printf "%s-server-tls" $cluster) "adminTlsSecret" (printf "%s-postgres-tls" $cluster) "identityTlsSecret" "wamn-identity-db-tls" "identityRole" $identityRole | toJson -}}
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
