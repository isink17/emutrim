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
