# Shows what is in flight in this repository before starting a task.
# Usage (from the repository root, or pass -Repo):
#   powershell -ExecutionPolicy Bypass -File scripts\check_branches.ps1
#   powershell ... -File scripts\check_branches.ps1 -Repo C:\path\to\clone -Base main
param(
  [string]$Repo = ".",
  [string]$Base = "main"
)
Push-Location $Repo
try {
  if (-not (git remote 2>$null)) {
    Write-Output "No git remote in $((Get-Location).Path). Run this in a clone with 'origin'."
    return
  }
  git fetch origin --prune 2>$null | Out-Null
  Write-Output "== remote branches =="
  git ls-remote --heads origin
  Write-Output ""
  $branches = git for-each-ref --format='%(refname:short)' refs/remotes/origin |
    Where-Object { $_ -notmatch 'HEAD' -and $_ -ne 'origin' -and $_ -ne "origin/$Base" }
  foreach ($b in $branches) {
    Write-Output "== $b (not in $Base) =="
    git log --oneline "origin/$Base..$b" 2>$null
    Write-Output ""
  }
  if (-not $branches) { Write-Output "No other branches." }
} finally {
  Pop-Location
}
