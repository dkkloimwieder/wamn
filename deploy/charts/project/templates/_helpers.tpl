{{- define "project.networkPolicyNames" -}}
{{- $name := .Values.operations.name -}}
{{- dict
    "databaseClients" (printf "%s-allow-project-database-clients" $name)
    "workerToDatabase" (printf "%s-allow-worker-to-project-database" $name)
    "operator" (include "project.operatorPolicy" .Values.operations.cluster)
    "replication" (printf "%s-allow-project-database-replication" $name)
    "peers" (and .Values.cluster (ge (int .Values.cluster.instances) 2) (printf "%s-allow-project-database-peers" $name))
    "cdcPostgres" (printf "%s-allow-cdc-to-postgres" $name)
    "cdcNats" (printf "%s-allow-cdc-to-nats" $name)
    "objectStorage" (printf "%s-allow-database-to-object-storage" $name)
    | toJson -}}
{{- end -}}

{{- define "project.objectStore" -}}
{{- printf "%s-store" . -}}
{{- end -}}

{{- define "project.operatorPolicy" -}}
{{- printf "%s-allow-cnpg-operator" . -}}
{{- end -}}

{{- define "project.retainedObject" -}}
{{- $object := .object -}}
{{- $meta := $object.metadata -}}
{{- if eq (dig "annotations" "helm.sh/resource-policy" "" $meta) "keep" -}}
{{- $name := printf "%s/%s" $object.kind $meta.name -}}
{{- if not (and
  (eq (dig "labels" "app.kubernetes.io/managed-by" "" $meta) "Helm")
  (eq (dig "annotations" "meta.helm.sh/release-name" "" $meta) .release.Name)
  (eq (dig "annotations" "meta.helm.sh/release-namespace" "" $meta) .release.Namespace)) -}}
  {{- fail (printf "%s does not belong to Helm release %s/%s" $name .release.Namespace .release.Name) -}}
{{- end -}}
{{- $database := dig "annotations" "wamn.dev/database" "" $meta -}}
{{- if and (eq $object.kind "Cluster") (ne $database .database) -}}
  {{- fail (printf "Cluster %s does not belong to database %s" $meta.name .database) -}}
{{- end -}}
{{- /* Keep the live spec. The UID and resource version make the apply conditional on the same object. */ -}}
{{- $uid := required (printf "%s has no UID" $name) $meta.uid -}}
{{- $metadata := merge (dict "uid" $uid) (pick $meta "name" "namespace" "resourceVersion") -}}
{{- printf "\n---\n%s" (toYaml (dict "apiVersion" $object.apiVersion "kind" $object.kind "metadata" $metadata "spec" $object.spec)) -}}
{{- end -}}
{{- end -}}

{{- define "project.namespace" -}}
{{- required "Set namespace." .Values.namespace -}}
{{- end -}}

{{- define "project.replicationCertificate" -}}
{{- printf "%s-client-repl" . -}}
{{- end -}}

{{- define "project.serverCertificate" -}}
{{- printf "%s-server-tls" . -}}
{{- end -}}
