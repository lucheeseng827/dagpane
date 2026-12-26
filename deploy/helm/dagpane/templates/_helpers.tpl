{{- define "dagpane.name" -}}
{{- .Chart.Name -}}
{{- end }}

{{/* 45 and not 63, so that a name with the longest suffix here still fits: a CronJob's name may
have 52 characters, since Kubernetes appends 11 to it for each Job. */}}
{{- define "dagpane.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}
{{- .Release.Name | trunc 45 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 45 | trimSuffix "-" -}}
{{- end -}}
{{- end }}

{{/* Labels every pod of the release has. A selector adds the component: "app" is the replicas
people open, in either mode, and "worker" the workers. */}}
{{- define "dagpane.selectorLabels" -}}
app.kubernetes.io/name: {{ include "dagpane.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "dagpane.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
{{ include "dagpane.selectorLabels" . }}
app.kubernetes.io/version: {{ .Values.image.tag | default .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{- define "dagpane.image" -}}
{{- $tag := .Values.image.tag | default .Chart.AppVersion -}}
{{- if .Values.image.digest -}}
{{- printf "%s:%s@%s" .Values.image.repository $tag .Values.image.digest -}}
{{- else -}}
{{- printf "%s:%s" .Values.image.repository $tag -}}
{{- end -}}
{{- end }}

{{/* What `serve` and `worker` are pointed at: the one manifest, or the directory of them. */}}
{{- define "dagpane.app" -}}
{{- if eq .Values.mode "host" -}}
/etc/dagpane
{{- else if .Values.existingConfigMap -}}
/etc/dagpane/{{ .Values.manifest }}
{{- else -}}
/etc/dagpane/{{ keys .Values.manifests | first }}
{{- end -}}
{{- end }}

{{/* The snapshot store, as --snapshots takes it. Empty: none. */}}
{{- define "dagpane.store" -}}
{{- if .Values.snapshots.persistence.enabled -}}
/var/lib/dagpane/snapshots
{{- else -}}
{{- .Values.snapshots.store -}}
{{- end -}}
{{- end }}

{{- define "dagpane.claim" -}}
{{- .Values.snapshots.persistence.existingClaim | default (printf "%s-snapshots" (include "dagpane.fullname" .)) -}}
{{- end }}

{{/* Whether sign-in is on: the key set is given, one way or the other. */}}
{{- define "dagpane.auth" -}}
{{- if or .Values.auth.jwks .Values.auth.existingConfigMap -}}true{{- end -}}
{{- end }}

{{- define "dagpane.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- .Values.serviceAccount.name | default (include "dagpane.fullname" .) -}}
{{- else -}}
{{- .Values.serviceAccount.name | default "default" -}}
{{- end -}}
{{- end }}

{{- define "dagpane.workerServiceAccountName" -}}
{{- if .Values.worker.serviceAccount.create -}}
{{- .Values.worker.serviceAccount.name | default (printf "%s-worker" (include "dagpane.fullname" .)) -}}
{{- else -}}
{{- .Values.worker.serviceAccount.name | default (include "dagpane.serviceAccountName" .) -}}
{{- end -}}
{{- end }}

{{/* Which roles this release has: "replicas" when each pulls for itself, "worker" when the
sources are the worker's, and nothing when another release publishes what these replicas read. */}}
{{- define "dagpane.readsSources" -}}
{{- if .Values.worker.enabled -}}worker{{- else if not (include "dagpane.store" .) -}}replicas{{- end -}}
{{- end }}

{{/* The environment of a pod, given (dict "root" $ "role" "replicas" | "worker"): what the store
needs, for both, and what the sources need, for the role that reads them. A name in both is
written once, since updates are merged by name, and as `env` has it, which is where a key that
may write the store goes. */}}
{{- define "dagpane.environment" -}}
{{- $v := .root.Values -}}
{{- $env := $v.snapshots.env -}}
{{- $from := $v.snapshots.envFrom -}}
{{- if eq .role (include "dagpane.readsSources" .root) -}}
  {{- $own := dict -}}
  {{- range $v.env -}}{{- $_ := set $own .name true -}}{{- end -}}
  {{- $env = list -}}
  {{- range $v.snapshots.env -}}{{- if not (hasKey $own .name) -}}{{- $env = append $env . -}}{{- end -}}{{- end -}}
  {{- $env = concat $env $v.env -}}
  {{- $from = concat $from $v.envFrom -}}
{{- end -}}
{{- with $env -}}
env:
  {{- toYaml . | nindent 2 }}
{{ end }}
{{- with $from -}}
envFrom:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end }}

{{/* What a pod with this environment has to say of the store's region, or of its address, given
(dict "env" … "names" …): the entries under those names, as JSON, up to the first whose value can be
read here. As the binary takes them, so a blank value is not one and the next name is asked, and as
Kubernetes does, so of a name that is there twice the last counts. A blank and a reference are said
all the same: the one hides what envFrom has, and what the other leads to may be blank. */}}
{{- define "dagpane.storeVariable" -}}
{{- $set := dict -}}
{{- range .env -}}
  {{- $entry := dict "value" (.value | default "" | toString | trim) -}}
  {{- if .valueFrom -}}{{- $entry = dict "from" .valueFrom -}}{{- end -}}
  {{- $_ := set $set .name $entry -}}
{{- end -}}
{{- $said := list -}}
{{- $settled := false -}}
{{- range .names -}}
  {{- if and (hasKey $set .) (not $settled) -}}
    {{- $entry := get $set . -}}
    {{- $said = append $said $entry -}}
    {{- $settled = $entry.value -}}
  {{- end -}}
{{- end -}}
{{- toJson $said -}}
{{- end }}

{{/* How long a replica may take to answer, in seconds. One that waits for snapshots answers from
the start, so this is what happens if it does not. */}}
{{- define "dagpane.startupSeconds" -}}
{{- if and (include "dagpane.store" .) (eq .Values.mode "serve") -}}
{{- max (int .Values.startupSeconds) (add (int .Values.snapshots.waitSeconds) 60) -}}
{{- else -}}
{{- int .Values.startupSeconds -}}
{{- end -}}
{{- end }}

{{/* The bucket of the store, and the objects in it that are dagpane's, as a policy names them. */}}
{{- define "dagpane.bucket" -}}
{{- regexReplaceAll "^s3://([^/]+).*$" .Values.snapshots.store "${1}" -}}
{{- end }}
{{- define "dagpane.objects" -}}
{{- printf "%s/*" (trimPrefix "s3://" .Values.snapshots.store | trimSuffix "/") -}}
{{- end }}

{{/* The most replicas of the app there can be, without the one more of a rollout. */}}
{{- define "dagpane.maxReplicas" -}}
{{- if .Values.autoscaling.enabled -}}{{- int .Values.autoscaling.maxReplicas -}}{{- else -}}{{- int .Values.replicas -}}{{- end -}}
{{- end }}

{{/* And the fewest. */}}
{{- define "dagpane.minReplicas" -}}
{{- if .Values.autoscaling.enabled -}}{{- int .Values.autoscaling.minReplicas -}}{{- else -}}{{- int .Values.replicas -}}{{- end -}}
{{- end }}

{{/* The host in an origin, without its scheme and port: what an Ingress rule matches. */}}
{{- define "dagpane.originHost" -}}
{{- . | lower | trimPrefix "https://" | trimPrefix "http://" | regexFind "^[^:]+" -}}
{{- end }}

{{/* A domain as an Ingress rule matches the apps under it: `*.` is one label there too. */}}
{{- define "dagpane.domainWildcard" -}}
{{- printf "*.%s" (. | lower | trimSuffix "." | trimPrefix "*.") -}}
{{- end }}

{{/* The hosts the Ingress serves, as a JSON list: ingress.hosts, or every host the server
answers for. */}}
{{- define "dagpane.ingressHosts" -}}
{{- $hosts := .Values.ingress.hosts -}}
{{- if not $hosts -}}
{{- range .Values.origins -}}{{- $hosts = append $hosts (include "dagpane.originHost" .) -}}{{- end -}}
{{- range .Values.domains -}}{{- $hosts = append $hosts (include "dagpane.domainWildcard" .) -}}{{- end -}}
{{- end -}}
{{- $hosts | uniq | toJson -}}
{{- end }}

{{/* What the replicas and the workers share, given (dict "root" $ "component" …): how the pod
is identified, confined and placed. */}}
{{- define "dagpane.podSpec" -}}
{{- $v := .root.Values -}}
automountServiceAccountToken: {{ $v.serviceAccount.automount }}
# Kubernetes would otherwise put the address of every Service in the namespace into the
# environment, and the one named dagpane as DAGPANE_PORT and the like.
enableServiceLinks: false
securityContext:
  runAsNonRoot: true
  {{- with $v.runAsUser }}
  runAsUser: {{ int64 . }}
  runAsGroup: {{ int64 . }}
  fsGroup: {{ int64 . }}
  {{- end }}
  # Only when the top of a volume is not already the group's: a store of many snapshots would
  # otherwise be walked file by file each time a pod starts.
  fsGroupChangePolicy: OnRootMismatch
  seccompProfile: { type: RuntimeDefault }
{{- with $v.imagePullSecrets }}
imagePullSecrets:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with $v.priorityClassName }}
priorityClassName: {{ . }}
{{- end }}
{{- if $v.topologySpread }}
topologySpreadConstraints:
  - maxSkew: 1
    topologyKey: kubernetes.io/hostname
    whenUnsatisfiable: ScheduleAnyway
    labelSelector:
      matchLabels:
        {{- include "dagpane.selectorLabels" .root | nindent 8 }}
        app.kubernetes.io/component: {{ .component }}
{{- end }}
{{- with $v.nodeSelector }}
nodeSelector:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with $v.tolerations }}
tolerations:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with $v.affinity }}
affinity:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end }}

{{/* The annotations of a pod, given (dict "root" $ "role" …): a digest of the files the chart
wrote for it, so that changing one rolls the pods that mount it. The files and not the objects
around them, whose labels change with the version of the chart. A ConfigMap the chart did not
write is not in it: the chart never sees it. */}}
{{- define "dagpane.podAnnotations" -}}
{{- $v := .root.Values -}}
{{- $files := dict "apps" (merge (dict) $v.manifests $v.files) -}}
{{- if eq .role "replicas" -}}{{- $_ := set $files "jwks" $v.auth.jwks -}}{{- end -}}
checksum/config: {{ $files | toJson | sha256sum }}
{{- with $v.podAnnotations }}
{{ toYaml . }}
{{- end }}
{{- end }}

{{/* The probes, the same for every role, given the seconds a start may take. The image has no
shell, so they are HTTP, and they ask the admin port: the app's port has no health endpoint. */}}
{{- define "dagpane.probes" -}}
# Until the first answer the other two are not asked. A replica that reads the sources itself
# answers once it has read them all; one that waits for snapshots, and a worker, at once.
startupProbe:
  httpGet: { path: /healthz, port: admin }
  periodSeconds: 2
  timeoutSeconds: 2
  failureThreshold: {{ div (add (int .) 1) 2 }}
# 503 while a replica waits for its first snapshots, while a source of a worker has none, and
# from the moment a stop begins. Quick, because drainSeconds has to outlast it.
readinessProbe:
  httpGet: { path: /readyz, port: admin }
  periodSeconds: 2
  timeoutSeconds: 2
  failureThreshold: 2
# 200 for as long as the process answers, a drain included, so it is only ever a hang that
# fails it. A minute of that: under `host`, opening an app that is not resident reads its
# sources on the threads that answer this too, and a slow source is not a reason to restart.
livenessProbe:
  httpGet: { path: /healthz, port: admin }
  periodSeconds: 10
  timeoutSeconds: 5
  failureThreshold: 6
{{- end }}

{{- define "dagpane.containerSecurity" -}}
securityContext:
  allowPrivilegeEscalation: false
  readOnlyRootFilesystem: true
  capabilities: { drop: ["ALL"] }
{{- end }}

{{/*
Refuse values that would install something that comes up and does not work, or works and is not
what was asked for. Each says what is wrong and what to write instead. What one value may hold
is values.schema.json's; what values may hold together is here. Rendered by deployment.yaml.
*/}}
{{- define "dagpane.validate" -}}
{{- $v := .Values -}}
{{- $host := eq $v.mode "host" -}}

{{- /* The apps. */ -}}
{{- if $v.existingConfigMap -}}
  {{- if or $v.manifests $v.files -}}
    {{- fail "existingConfigMap replaces manifests and files: put every file in one place or the other" -}}
  {{- end -}}
  {{- if and (not $host) (not (hasSuffix ".toml" $v.manifest)) -}}
    {{- fail (printf "manifest names the key in existingConfigMap that is the app, such as app.toml (got %q)" $v.manifest) -}}
  {{- end -}}
{{- else if not $v.manifests -}}
  {{- fail "there is no app to run: put its manifest in manifests, by file name (manifests: { sales.toml: ... }), or name a ConfigMap that holds it in existingConfigMap" -}}
{{- end -}}
{{- if and (not $host) (gt (len $v.manifests) 1) -}}
  {{- fail (printf "mode serve runs one app and manifests has %d (%s): use mode host, which serves each at an address of its own, or install one release for each" (len $v.manifests) (keys $v.manifests | sortAlpha | join ", ")) -}}
{{- end -}}
{{- range $name, $_ := $v.manifests -}}
  {{- if not (regexMatch "^[-._a-zA-Z0-9]+\\.toml$" $name) -}}
    {{- fail (printf "manifests: %q is not a manifest's file name. It ends in .toml and holds letters, digits, dots, dashes and underscores" $name) -}}
  {{- end -}}
  {{- if and $host (not (regexMatch "^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?\\.toml$" $name)) -}}
    {{- fail (printf "manifests: in mode host %q would be skipped. Its name without .toml becomes the first label of a host name: lowercase letters, digits and dashes" $name) -}}
  {{- end -}}
{{- end -}}
{{- range $name, $_ := $v.files -}}
  {{- if hasSuffix ".toml" $name -}}
    {{- fail (printf "files: %s is a manifest by its name, and belongs in manifests" $name) -}}
  {{- end -}}
  {{- if or (not (regexMatch "^[-._a-zA-Z0-9]+$" $name)) (hasPrefix ".." $name) -}}
    {{- fail (printf "files: %q cannot be a file here. A ConfigMap has no directories: letters, digits, dots, dashes and underscores" $name) -}}
  {{- end -}}
{{- end -}}

{{- /* Their addresses. */ -}}
{{- if $host -}}
  {{- if not $v.domains -}}
    {{- fail "mode host needs domains, the names the apps sit under (domains: [example.com] serves sales.toml at sales.example.com): without one every app answers only at <app>.localhost and everything else is 404" -}}
  {{- end -}}
  {{- if $v.origins -}}
    {{- fail "origins is for mode serve: in mode host a page may connect from the address it was opened at, which domains decides" -}}
  {{- end -}}
{{- else -}}
  {{- if not $v.origins -}}
    {{- fail "mode serve needs origins, every address people open the app at (origins: [\"https://sales.example.com\"]): without one the page loads and its controls do nothing" -}}
  {{- end -}}
  {{- if $v.domains -}}
    {{- fail "domains is for mode host: in mode serve, write whole addresses in origins" -}}
  {{- end -}}
{{- end -}}
{{- range $v.origins -}}
  {{- if not (regexMatch "^[hH][tT][tT][pP][sS]?://[^/?#@,\\s]+$" .) -}}
    {{- fail (printf "origins: %q is not what a browser sends. Write the scheme, the host and a port if there is one, and nothing after it, not even a slash: https://sales.example.com" .) -}}
  {{- end -}}
{{- end -}}
{{- range $v.domains -}}
  {{- if not (regexMatch "^(\\*\\.)?[a-zA-Z0-9]([-a-zA-Z0-9.]*[a-zA-Z0-9])?\\.?$" .) -}}
    {{- fail (printf "domains: %q is not a domain. Write the name alone, with no scheme, port or path: example.com" .) -}}
  {{- end -}}
{{- end -}}

{{- /* Sign-in: all of it or none of it. */ -}}
{{- $a := $v.auth -}}
{{- if include "dagpane.auth" . -}}
  {{- if and $a.jwks $a.existingConfigMap -}}
    {{- fail "auth.jwks and auth.existingConfigMap both give the key set: keep one" -}}
  {{- end -}}
  {{- if and $a.jwks (not (hasKey (fromJson $a.jwks) "keys")) -}}
    {{- fail "auth.jwks is the provider's JWKS document itself, JSON with a \"keys\" list, not its address or a path to it: --set-file auth.jwks=jwks.json" -}}
  {{- end -}}
  {{- if or (not $a.issuer) (not $a.audience) -}}
    {{- fail "auth has a key set and needs auth.issuer and auth.audience too: a provider signs tokens for every service it knows, and without both any of them opens this one" -}}
  {{- end -}}
  {{- if eq (empty $a.appsClaim) (not $a.anyApp) -}}
    {{- fail "auth needs exactly one of auth.appsClaim, the claim that lists the apps a token opens, and auth.anyApp: true, every valid token opening every app" -}}
  {{- end -}}
  {{- $flow := without (list $a.authorizeUrl $a.tokenUrl $a.clientId) "" -}}
  {{- if not (has (len $flow) (list 0 3)) -}}
    {{- fail "a browser sign-in needs all three of auth.authorizeUrl, auth.tokenUrl and auth.clientId, or none of them: with some, the button fails after the redirect" -}}
  {{- end -}}
  {{- if and $a.scope (not $flow) -}}
    {{- fail "auth.scope is what a browser sign-in asks for, and auth.authorizeUrl, auth.tokenUrl and auth.clientId do not configure one" -}}
  {{- end -}}
{{- else if or $a.issuer $a.audience $a.appsClaim $a.anyApp $a.authorizeUrl $a.tokenUrl $a.clientId $a.scope -}}
  {{- fail "auth is set without a key set, so nothing would be authenticated: give the provider's JWKS document in auth.jwks, or a ConfigMap that holds it in auth.existingConfigMap" -}}
{{- end -}}

{{- /* Arguments the chart writes itself, and where each comes from. */ -}}
{{- $fixed := "the Services and the probes, which are fixed to it" -}}
{{- $written := dict "--port" $fixed "--bind" $fixed "--admin-port" $fixed "--admin-bind" $fixed "--origin" "origins" "--domain" "domains" "--drain-seconds" "drainSeconds" "--budget-mb" "budgetMb" "--snapshots" "snapshots" "--snapshots-wait-seconds" "snapshots.waitSeconds" "--parallel" "parallel" "--once" "schedule" "--auth-jwks" "auth" "--auth-issuer" "auth" "--auth-audience" "auth" "--auth-apps-claim" "auth" "--auth-any-app" "auth" "--auth-authorize-url" "auth" "--auth-token-url" "auth" "--auth-client-id" "auth" "--auth-scope" "auth" -}}
{{- range $list, $args := dict "extraArgs" $v.extraArgs "worker.extraArgs" $v.worker.extraArgs -}}
  {{- range $args -}}
    {{- $flag := regexFind "^--[^=]+" . -}}
    {{- if hasKey $written $flag -}}
      {{- $from := get $written $flag -}}
      {{- if and (eq $list "worker.extraArgs") (has $flag (list "--parallel" "--once" "--drain-seconds")) -}}
        {{- $from = printf "worker.%s" $from -}}
      {{- end -}}
      {{- fail (printf "%s: the chart writes %s itself, from %s" $list $flag $from) -}}
    {{- end -}}
  {{- end -}}
{{- end -}}

{{- /* Memory. Only for a limit in Mi or Gi, which is how they are written. */ -}}
{{- $limit := dig "limits" "memory" "" $v.resources | toString -}}
{{- if and $host (regexMatch "^[0-9]+(Mi|Gi)$" $limit) -}}
  {{- $mb := regexFind "^[0-9]+" $limit | int64 -}}
  {{- if hasSuffix "Gi" $limit -}}{{- $mb = mul $mb 1024 -}}{{- end -}}
  {{- if ge (int64 $v.budgetMb) $mb -}}
    {{- fail (printf "budgetMb is %d and resources.limits.memory is %s: the budget is source rows alone, so a replica that used it would be killed. Raise the limit well above the budget, or lower the budget" (int64 $v.budgetMb) $limit) -}}
  {{- end -}}
{{- end -}}

{{- /* Scaling. */ -}}
{{- if $v.autoscaling.enabled -}}
  {{- if gt (int $v.autoscaling.minReplicas) (int $v.autoscaling.maxReplicas) -}}
    {{- fail (printf "autoscaling.minReplicas is %d and maxReplicas is %d" (int $v.autoscaling.minReplicas) (int $v.autoscaling.maxReplicas)) -}}
  {{- end -}}
  {{- if not (dig "requests" "cpu" "" $v.resources) -}}
    {{- fail "autoscaling measures CPU against resources.requests.cpu, and there is none: without it the autoscaler never acts" -}}
  {{- end -}}
{{- end -}}

{{- /* The snapshot store. */ -}}
{{- $p := $v.snapshots.persistence -}}
{{- if and $v.snapshots.store $p.enabled -}}
  {{- fail "snapshots.store and snapshots.persistence are two places for the snapshots: keep one" -}}
{{- end -}}
{{- if and $v.snapshots.store (not (regexMatch "^((s3|gs)://[^/]+|abfss://[^/@]+@[^/]+|https://[^/]+[.]blob[.][^/]+/[^/]+)(/.*)?$" $v.snapshots.store)) -}}
  {{- fail (printf "snapshots.store is a bucket, s3://bucket/prefix, gs://bucket/prefix or abfss://container@account.dfs.core.windows.net/prefix (got %q). For a directory on a shared volume use snapshots.persistence" $v.snapshots.store) -}}
{{- end -}}
{{- if and $v.worker.enabled (not (include "dagpane.store" .)) -}}
  {{- fail "worker.enabled needs somewhere to publish what it pulls: snapshots.store (a bucket, such as s3://bucket/prefix), or snapshots.persistence for a volume every pod mounts" -}}
{{- end -}}
{{- if $v.worker.schedule -}}
  {{- if not $v.worker.enabled -}}
    {{- fail "worker.schedule says when the worker runs, and there is no worker: set worker.enabled" -}}
  {{- end -}}
  {{- if ne (int $v.worker.replicas) 1 -}}
    {{- fail (printf "worker.schedule starts one pod at a time, and worker.replicas is %d: that is for workers that stay up. Leave one of the two out" (int $v.worker.replicas)) -}}
  {{- end -}}
{{- end -}}

{{- /* The environment: who gets what, where getting it wrong shows as something else. */ -}}
{{- if include "dagpane.store" . -}}
  {{- if and (or $v.env $v.envFrom) (not $v.worker.enabled) -}}
    {{- fail "env and envFrom are for the pods that read the sources, and with a snapshot store and no worker this release has none: its replicas show what another release's worker publishes. Put what the store needs in snapshots.env, or set worker.enabled" -}}
  {{- end -}}
  {{- /* Only a store on S3 is looked for by these; an S3 source of a worker's may need them all the same. */ -}}
  {{- if hasPrefix "s3://" $v.snapshots.store -}}
    {{- range $same := list (list "AWS_REGION" "AWS_DEFAULT_REGION") (list "AWS_ENDPOINT_URL_S3" "AWS_ENDPOINT_URL") -}}
      {{- $page := include "dagpane.storeVariable" (dict "env" $v.snapshots.env "names" $same) -}}
      {{- $pull := include "dagpane.storeVariable" (dict "env" (concat $v.snapshots.env $v.env) "names" $same) -}}
      {{- if ne $page $pull -}}
        {{- $own := list -}}
        {{- range $v.env -}}{{- if has .name $same -}}{{- $own = append $own .name -}}{{- end -}}{{- end -}}
        {{- $own = $own | uniq | join " and " -}}
        {{- $shared := false -}}
        {{- range $v.snapshots.env -}}{{- if has .name $same -}}{{- $shared = true -}}{{- end -}}{{- end -}}
        {{- if not $shared -}}
          {{- fail (printf "env has %s, and with a snapshot store env goes to the worker alone. The replicas read the store too and would look for it somewhere else: put it in snapshots.env, which every pod gets" $own) -}}
        {{- end -}}
        {{- $differs := "it is not what snapshots.env gives the replicas" -}}
        {{- if contains "\"from\":" (print $page $pull) -}}
          {{- $differs = "the chart cannot see whether it is what snapshots.env gives the replicas" -}}
        {{- end -}}
        {{- fail (printf "env has %s, and %s. The worker and the replicas would look for the store in two places: leave it out of env, since the worker gets snapshots.env too" $own $differs) -}}
      {{- end -}}
    {{- end -}}
  {{- end -}}
{{- else if or $v.snapshots.env $v.snapshots.envFrom -}}
  {{- fail "snapshots.env and snapshots.envFrom are what a snapshot store needs, and there is none: set snapshots.store, or put what the sources need in env" -}}
{{- end -}}
{{- if and $p.enabled (not $p.existingClaim) -}}
  {{- if not $v.worker.enabled -}}
    {{- fail "snapshots.persistence would make an empty volume that nothing writes to: set worker.enabled, or name in snapshots.persistence.existingClaim the claim another worker writes" -}}
  {{- end -}}
  {{- if ne $p.accessMode "ReadWriteMany" -}}
    {{- $pods := add (int (include "dagpane.maxReplicas" .)) (int $v.worker.replicas) -}}
    {{- fail (printf "snapshots.persistence.accessMode is %s and %d pods mount the volume: such a volume is attached to one node at a time, so a pod on any other node would wait in ContainerCreating for ever. Use ReadWriteMany with a storage class that has it, or a bucket in snapshots.store. On a cluster of a single node, make the claim yourself and name it in snapshots.persistence.existingClaim" $p.accessMode $pods) -}}
  {{- end -}}
{{- end -}}

{{- /* Settings that would reach nothing. */ -}}
{{- if and $v.serviceAccount.annotations (not $v.serviceAccount.create) -}}
  {{- fail "serviceAccount.annotations are for an account the chart makes: set serviceAccount.create, or annotate the existing account yourself" -}}
{{- end -}}
{{- if and $v.worker.serviceAccount.annotations (not $v.worker.serviceAccount.create) -}}
  {{- fail "worker.serviceAccount.annotations are for an account the chart makes: set worker.serviceAccount.create, or annotate the existing account yourself" -}}
{{- end -}}
{{- if and $v.metrics.prometheusRule.enabled (not $v.metrics.serviceMonitor.enabled) -}}
  {{- fail "metrics.prometheusRule needs metrics.serviceMonitor: alerts over metrics nobody scrapes never fire, which looks the same as nothing being wrong" -}}
{{- end -}}
{{- if and $v.networkPolicy.enabled $v.metrics.serviceMonitor.enabled (not $v.networkPolicy.adminFrom) -}}
  {{- fail "networkPolicy.enabled closes the admin port, and metrics.serviceMonitor has Prometheus read it: name Prometheus in networkPolicy.adminFrom" -}}
{{- end -}}

{{- /* An Ingress rule for a host the server refuses is a dead page. */ -}}
{{- if $v.ingress.enabled -}}
  {{- $served := list -}}
  {{- range $v.origins -}}{{- $served = append $served (include "dagpane.originHost" .) -}}{{- end -}}
  {{- $zones := list -}}
  {{- range $v.domains -}}{{- $zones = append $zones (include "dagpane.domainWildcard" .) -}}{{- end -}}
  {{- range $v.ingress.hosts -}}
    {{- $h := lower . -}}
    {{- if and (not $host) (not (has $h $served)) -}}
      {{- fail (printf "ingress.hosts: %s is not the host of any of origins, so its page would load with dead controls. Add https://%s to origins" . .) -}}
    {{- end -}}
    {{- if and $host (not (has (regexReplaceAll "^[^.]+" $h "*") $zones)) -}}
      {{- fail (printf "ingress.hosts: %s is not one label under any of domains (%s), so it would answer 404" . ($v.domains | join ", ")) -}}
    {{- end -}}
  {{- end -}}
{{- end -}}
{{- end }}
