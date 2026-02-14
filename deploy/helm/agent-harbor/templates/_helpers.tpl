{{/*
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
*/}}

{{/*
Expand the name of the chart.
*/}}
{{- define "agent-harbor.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
We truncate at 63 chars because some Kubernetes name fields are limited to this (by the DNS naming spec).
If release name contains chart name it will be used as a full name.
*/}}
{{- define "agent-harbor.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Create chart name and version as used by the chart label.
*/}}
{{- define "agent-harbor.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels
*/}}
{{- define "agent-harbor.labels" -}}
helm.sh/chart: {{ include "agent-harbor.chart" . }}
{{ include "agent-harbor.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- with .Values.commonLabels }}
{{ toYaml . }}
{{- end }}
{{- end }}

{{/*
Selector labels
*/}}
{{- define "agent-harbor.selectorLabels" -}}
app.kubernetes.io/name: {{ include "agent-harbor.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
Access Point labels
*/}}
{{- define "agent-harbor.accessPoint.labels" -}}
{{ include "agent-harbor.labels" . }}
app.kubernetes.io/component: access-point
{{- end }}

{{/*
Access Point selector labels
*/}}
{{- define "agent-harbor.accessPoint.selectorLabels" -}}
{{ include "agent-harbor.selectorLabels" . }}
app.kubernetes.io/component: access-point
{{- end }}

{{/*
Admin API labels
*/}}
{{- define "agent-harbor.adminApi.labels" -}}
{{ include "agent-harbor.labels" . }}
app.kubernetes.io/component: admin-api
{{- end }}

{{/*
Admin API selector labels
*/}}
{{- define "agent-harbor.adminApi.selectorLabels" -}}
{{ include "agent-harbor.selectorLabels" . }}
app.kubernetes.io/component: admin-api
{{- end }}

{{/*
WebUI labels
*/}}
{{- define "agent-harbor.webui.labels" -}}
{{ include "agent-harbor.labels" . }}
app.kubernetes.io/component: webui
{{- end }}

{{/*
WebUI selector labels
*/}}
{{- define "agent-harbor.webui.selectorLabels" -}}
{{ include "agent-harbor.selectorLabels" . }}
app.kubernetes.io/component: webui
{{- end }}

{{/*
Create the name of the service account to use
*/}}
{{- define "agent-harbor.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "agent-harbor.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Database URL helper
Returns the database connection URL
*/}}
{{- define "agent-harbor.databaseUrl" -}}
{{- if .Values.database.external.enabled }}
{{- .Values.database.external.url }}
{{- else if .Values.postgresql.enabled }}
{{- $host := printf "%s-postgresql" (include "agent-harbor.fullname" .) }}
{{- $port := "5432" }}
{{- $user := .Values.postgresql.auth.username }}
{{- $db := .Values.postgresql.auth.database }}
{{- printf "postgresql://%s@%s:%s/%s" $user $host $port $db }}
{{- end }}
{{- end }}

{{/*
Secret name helper
Returns the name of the secret containing credentials
*/}}
{{- define "agent-harbor.secretName" -}}
{{- if .Values.secrets.existingSecret }}
{{- .Values.secrets.existingSecret }}
{{- else }}
{{- printf "%s-secrets" (include "agent-harbor.fullname" .) }}
{{- end }}
{{- end }}

{{/*
PostgreSQL secret name helper
*/}}
{{- define "agent-harbor.postgresql.secretName" -}}
{{- if .Values.postgresql.auth.existingSecret }}
{{- .Values.postgresql.auth.existingSecret }}
{{- else }}
{{- printf "%s-postgresql" (include "agent-harbor.fullname" .) }}
{{- end }}
{{- end }}

{{/*
Access Point image
*/}}
{{- define "agent-harbor.accessPoint.image" -}}
{{- $tag := .Values.accessPoint.image.tag | default .Chart.AppVersion }}
{{- printf "%s:%s" .Values.accessPoint.image.repository $tag }}
{{- end }}

{{/*
Admin API image
*/}}
{{- define "agent-harbor.adminApi.image" -}}
{{- $tag := .Values.adminApi.image.tag | default .Chart.AppVersion }}
{{- printf "%s:%s" .Values.adminApi.image.repository $tag }}
{{- end }}

{{/*
WebUI image
*/}}
{{- define "agent-harbor.webui.image" -}}
{{- $tag := .Values.webui.image.tag | default .Chart.AppVersion }}
{{- printf "%s:%s" .Values.webui.image.repository $tag }}
{{- end }}
