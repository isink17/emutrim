$ErrorActionPreference = 'Stop'

function Read-Workflow([string]$name) {
    $path = Join-Path $PSScriptRoot "..\workflows\$name"
    if (-not (Test-Path -LiteralPath $path)) { throw "Missing workflow: $name" }
    return Get-Content -LiteralPath $path -Raw
}

function Assert-Contains([string]$text, [string]$pattern, [string]$message) {
    if ($text -notmatch $pattern) { throw $message }
}

function Assert-NotContains([string]$text, [string]$pattern, [string]$message) {
    if ($text -match $pattern) { throw $message }
}

$npm = Read-Workflow 'npm-package.yml'
$release = Read-Workflow 'release.yml'
$candidate = Read-Workflow 'release-candidate.yml'

# Candidate staging is a non-publishing pull-request workflow.
Assert-Contains $candidate '(?im)^permissions:\s*\r?\n\s+contents:\s*read' 'candidate workflow must keep contents read-only'
Assert-Contains $candidate '(?im)^\s*pull_request:' 'candidate workflow must be pull-request triggered'
Assert-Contains $candidate '(?im)^\s*push:\s*\r?\n\s+branches:\s*\r?\n\s+- ''release/v1\.0''' 'candidate workflow must stage the exact release integration branch'
Assert-Contains $candidate '(?im)github\.event\.pull_request\.head\.sha \|\| ''''' 'candidate workflow must handle push events without a pull-request SHA'
Assert-NotContains $candidate '(?im)^\s*tags:' 'candidate workflow must not be tag-triggered'
Assert-NotContains $candidate '(?im)^\s*run:.*(?:npm\s+publish|gh\s+release|git\s+push|git\s+tag)' 'candidate workflow must not publish or mutate refs'
Assert-NotContains $candidate '(?im)\b(?:npm\s+publish|gh\s+release\s+(?:create|upload)|git\s+push|git\s+tag)\b' 'candidate workflow contains a publication or tag operation'
Assert-Contains $candidate '(?im)Compress-Archive|tar\s+-czf' 'candidate workflow must stage an offline archive'

# Pull-request/push package checks must never publish or obtain write permission.
Assert-Contains $npm 'permissions:\s*\r?\n\s+contents:\s*read' 'npm workflow must keep contents read-only'
Assert-NotContains $npm '(?im)^\s*(permissions:.*write|contents:\s*write|id-token:\s*write|\s*run:\s*npm\s+publish)' 'npm candidate workflow grants publication capability'
Assert-NotContains $npm '(?im)^\s*run:\s*gh\s+(release|repo)' 'npm candidate workflow invokes GitHub publication'
Assert-Contains $npm '(?im)npm\s+pack' 'npm workflow must exercise offline packaging'

# The tag workflow is the only publication boundary, and it must be explicit.
Assert-Contains $release '(?im)^\s*on:\s*\r?\n\s+push:\s*\r?\n\s+tags:' 'release workflow must be tag-triggered'
Assert-Contains $release '(?im)gh\s+release\s+(create|upload)' 'release workflow must contain the explicit release boundary'
Assert-Contains $release '(?im)npm\s+publish' 'npm publication must remain in the publication workflow'
Assert-NotContains $release '(?im)^\s*on:\s*\r?\n\s+pull_request:' 'publication workflow must not be pull-request triggered'

Write-Output 'RELEASE_WORKFLOW_ISOLATION_PASS'
