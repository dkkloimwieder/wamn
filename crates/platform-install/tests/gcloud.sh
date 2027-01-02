#!/bin/sh
# Stand-in for gcloud. It keeps its state next to the link that runs it.
set -eu
cd "${0%/*}"
echo "$*" >> calls
if test -f refuse && test "$(cat refuse)" = "$3"; then
    echo denied >&2
    exit 1
fi
list() {
    printf '['
    if test -f "$1"; then paste -sd, "$1"; fi
    echo ']'
}
global=projects/sample/locations/global
reference=projects/123/locations/global
action=$3
file=$2.access
if test "$2" = repositories; then file=$4.access; fi
case "$1 $2 $3" in
    'artifacts repositories list')
        list repositories;;
    'artifacts repositories create')
        printf '{"name":"projects/%s/locations/%s/repositories/%s","format":"DOCKER","mode":"STANDARD_REPOSITORY","dockerConfig":{}}\n' "${10}" "$6" "$4" >> repositories;;
    'kms keyrings list'|'kms keys list'|'storage buckets list'|\
    'certificate-manager dns-authorizations list'|'certificate-manager certificates list'|'dns record-sets list')
        list "$2";;
    'certificate-manager dns-authorizations create')
        echo "{\"name\":\"$global/dnsAuthorizations/$4\",\"domain\":\"$6\",\"dnsResourceRecord\":{\"type\":\"CNAME\",\"name\":\"_acme-challenge.$6.\",\"data\":\"token.example.\"}}" >> "$2";;
    'certificate-manager certificates create')
        echo "{\"name\":\"$global/certificates/$4\",\"managed\":{\"domains\":[\"$6\"],\"dnsAuthorizations\":[\"$reference/dnsAuthorizations/$8\"],\"state\":\"PROVISIONING\"}}" >> "$2";;
    'certificate-manager maps entries')
        case "$4" in
            list) list entries;;
            create) echo "{\"name\":\"$global/certificateMaps/$7/certificateMapEntries/$5\",\"hostname\":\"$9\",\"certificates\":[\"$reference/certificates/${11}\"]}" >> entries;;
            *) exit 2;;
        esac;;
    'dns record-sets create')
        echo "{\"name\":\"$4\",\"type\":\"$8\",\"ttl\":${10},\"rrdatas\":[\"${12}\"]}" >> "$2";;
    'compute addresses describe')
        test "$4 $5" = "edge --global"
        echo '{"address":"192.0.2.1"}';;
    'kms keyrings create')
        echo "{\"name\":\"projects/$8/locations/$6/keyRings/$4\"}" > keyrings;;
    'kms keys create')
        echo "{\"name\":\"projects/${12}/locations/$8/keyRings/$6/cryptoKeys/$4\",\"purpose\":\"ENCRYPT_DECRYPT\",\"primary\":{\"state\":\"ENABLED\"}}" > keys;;
    'storage buckets create')
        if test -f taken; then echo unavailable >&2; exit 1; fi
        echo "{\"name\":\"${4#gs://}\",\"location\":\"$6\",\"projectNumber\":\"123\",\"iamConfiguration\":{\"uniformBucketLevelAccess\":{\"enabled\":true},\"publicAccessPrevention\":\"enforced\"},\"softDeletePolicy\":{\"retentionDurationSeconds\":2592000}}" > buckets;;
    'storage buckets describe')
        if test -f taken; then cat taken; else cat buckets; fi;;
    *' get-iam-policy')
        printf '{"bindings":['
        if test -f "$file"; then paste -sd, "$file"; fi
        echo ']}';;
    *' add-iam-policy-binding')
        while test "$1" != --member; do shift; done
        echo "{\"role\":\"$4\",\"members\":[\"$2\"]}" >> "$file";;
    *) exit 2;;
esac
if test -f remaining && { test "$3" = create || test "$4" = create || test "$action" = add-iam-policy-binding; }; then
    remaining=$(cat remaining)
    if test "$remaining" = 1; then exit 1; fi
    echo "$((remaining - 1))" > remaining
fi
