#!/bin/sh
# Stand-in for gcloud. It keeps its state next to the link that runs it.
set -eu
cd "${0%/*}"
echo "$*" >> calls
if test -f refuse && test "$(cat refuse)" = "$3"; then
    echo denied >&2
    exit 1
fi
case "$1 $2 $3" in
    'kms keyrings list'|'kms keys list'|'storage buckets list')
        printf '['
        if test -f "$2"; then cat "$2"; fi
        echo ']';;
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
        if test -f "$2.access"; then paste -sd, "$2.access"; fi
        echo ']}';;
    *' add-iam-policy-binding')
        file=$2.access
        while test "$1" != --member; do shift; done
        echo "{\"role\":\"$4\",\"members\":[\"$2\"]}" >> "$file";;
    *) exit 2;;
esac
