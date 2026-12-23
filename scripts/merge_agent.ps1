# merge_agent.ps1 - coordinator helper: merge an agent branch into main,
# run the required test suite, push origin main and reset the agent worktree
# to main. No force anywhere; stops clearly on conflicts or test failures.
#
# Run from anywhere (defaults target C:\Users\victor\Desktop\Projects\1c\1c-rust):
#   powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-b
#   powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-c -Worktree C:\tmp\rea-tools\vm-share-c\repo
#   powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-a -DryRun
#
# Parameters:
#   -Branch <name>    agent branch to merge (default "agent-a")
#   -Repo <path>      main repository (default C:\Users\victor\Desktop\Projects\1c\1c-rust)
#   -Worktree <path>  agent worktree to reset to main after a green merge;
#                     default is derived for `agent-<x>` branches as
#                     C:\tmp\rea-tools\vm-share-<x>\repo (empty = skip reset
#                     when the pattern does not match)
#   -Message <text>   merge commit message (default: git's "Merge branch '...'")
#   -NoPush           do not run `git push origin main`
#   -SkipReset        do not reset the agent worktree
#   -NoTests          skip cargo tests (not recommended; use only for docs merges)
#   -DryRun           print the planned steps and exit without changing anything
#
# Steps:
#   1. verify main repo on branch `main` with a clean working tree, branch exists
#   2. git fetch origin --prune (warning only when offline)
#   3. git merge --no-edit <Branch>; on conflict: list files, abort merge,
#      main stays unchanged, exit 1
#   4. cargo test --lib; cargo test --bin gui; cargo test --bin remove1c-server
#      (on failure: stop without pushing, main is left at the local merge
#      commit and the original HEAD is printed for an explicit local reset)
#   5. git push origin main (unless -NoPush); push failure stops clearly
#   6. reset the agent worktree to main (only if the worktree is clean and on
#      the agent branch; uncommitted work is never discarded)
#
# Exit codes: 0 success, 1 failure, 2 usage/precondition error.
param(
  [string]$Branch = "agent-a",
  [string]$Repo = "C:\Users\victor\Desktop\Projects\1c\1c-rust",
  [string]$Worktree = "",
  [string]$Message = "",
  [switch]$NoPush,
  [switch]$SkipReset,
  [switch]$NoTests,
  [switch]$DryRun
)

$ErrorActionPreference = "Stop"

function Invoke-Git {
  param([string]$GitDir, [string[]]$GitArgs, [switch]$Capture)
  if ($Capture) {
    $out = & git -C $GitDir @GitArgs 2>$null
    return @{ Code = $LASTEXITCODE; Output = @($out) }
  }
  Write-Host ">> git -C `"$GitDir`" $($GitArgs -join ' ')"
  & git -C $GitDir @GitArgs
  return $LASTEXITCODE
}

if (-not (Test-Path -LiteralPath (Join-Path $Repo ".git"))) {
  Write-Host "error: $Repo is not a git repository"
  exit 2
}

$current = Invoke-Git $Repo @("rev-parse", "--abbrev-ref", "HEAD") -Capture
$currentBranch = ($current.Output | Select-Object -First 1)
if ($current.Code -ne 0 -or $currentBranch -ne "main") {
  Write-Host "error: main repository must be on branch 'main' (now: '$currentBranch'); check out main first"
  exit 2
}

$status = Invoke-Git $Repo @("status", "--porcelain") -Capture
if ($status.Code -ne 0) {
  Write-Host "error: git status failed in $Repo"
  exit 2
}
if (($status.Output | Where-Object { $_ -and $_.Trim() }).Count -gt 0) {
  Write-Host "error: main repository has uncommitted changes; commit/stash them before merging:"
  $status.Output | Where-Object { $_ -and $_.Trim() } | ForEach-Object { Write-Host "  $_" }
  exit 2
}

$branchCheck = Invoke-Git $Repo @("rev-parse", "--verify", "--quiet", "refs/heads/$Branch") -Capture
if ($branchCheck.Code -ne 0) {
  Write-Host "error: branch '$Branch' does not exist in $Repo"
  exit 2
}
$branchTip = ($branchCheck.Output | Select-Object -First 1)

if (-not $Worktree -and $Branch -match '^agent-([A-Za-z0-9]+)$') {
  $Worktree = "C:\tmp\rea-tools\vm-share-$($Matches[1].ToLower())\repo"
}

$before = (Invoke-Git $Repo @("rev-parse", "HEAD") -Capture).Output | Select-Object -First 1
Write-Host "merge_agent: repo=$Repo branch=$Branch tip=$branchTip main=$before"
if ($Worktree) { Write-Host "merge_agent: worktree=$Worktree" }

if ($DryRun) {
  Write-Host "[dry-run] git -C `"$Repo`" fetch origin --prune"
  if ($Message) { Write-Host "[dry-run] git -C `"$Repo`" merge --no-edit -m `"$Message`" $Branch" }
  else { Write-Host "[dry-run] git -C `"$Repo`" merge --no-edit $Branch" }
  if (-not $NoTests) {
    Write-Host "[dry-run] cargo test --lib"
    Write-Host "[dry-run] cargo test --bin gui"
    Write-Host "[dry-run] cargo test --bin remove1c-server"
  }
  if (-not $NoPush) { Write-Host "[dry-run] git -C `"$Repo`" push origin main" }
  if (-not $SkipReset -and $Worktree) { Write-Host "[dry-run] git -C `"$Worktree`" reset --hard main (only if clean and on $Branch)" }
  Write-Host "[dry-run] no changes made"
  exit 0
}

# Fetch is best-effort: agents commit locally and may be offline; a push will
# fail clearly later if origin is unreachable.
$fetchCode = Invoke-Git $Repo @("fetch", "origin", "--prune")
if ($fetchCode -ne 0) {
  Write-Host "warning: git fetch origin --prune failed (exit $fetchCode); continuing with local refs"
}

$mergeArgs = @("merge", "--no-edit")
if ($Message) { $mergeArgs += @("-m", $Message) }
$mergeArgs += $Branch
$mergeCode = Invoke-Git $Repo $mergeArgs
if ($mergeCode -ne 0) {
  $unmerged = Invoke-Git $Repo @("diff", "--name-only", "--diff-filter=U") -Capture
  $conflicts = @($unmerged.Output | Where-Object { $_ -and $_.Trim() })
  if ($conflicts.Count -gt 0) {
    Write-Host "error: merge conflict merging '$Branch' into main; conflicted files:"
    $conflicts | ForEach-Object { Write-Host "  $_" }
  } else {
    Write-Host "error: git merge '$Branch' failed with exit code $mergeCode"
  }
  $mergeHead = Invoke-Git $Repo @("rev-parse", "--verify", "--quiet", "MERGE_HEAD") -Capture
  if ($mergeHead.Code -eq 0) {
    Invoke-Git $Repo @("merge", "--abort") | Out-Null
    Write-Host "merge aborted; main is unchanged at $before"
  } else {
    Write-Host "main is at $before; inspect 'git -C `"$Repo`" status'"
  }
  exit 1
}

$afterMerge = (Invoke-Git $Repo @("rev-parse", "HEAD") -Capture).Output | Select-Object -First 1
Write-Host "merge_agent: main is now $afterMerge"

if (-not $NoTests) {
  $toolchain = "C:\tmp\rea-tools\winlibs\app\mingw64\bin"
  if (Test-Path -LiteralPath $toolchain) {
    $env:PATH = "$toolchain;$env:PATH"
  }
  Push-Location $Repo
  $testSteps = @(
    @("lib", @("test", "--lib")),
    @("bin gui", @("test", "--bin", "gui")),
    @("bin remove1c-server", @("test", "--bin", "remove1c-server"))
  )
  $failedStep = $null
  try {
    foreach ($step in $testSteps) {
      $name = $step[0]
      $cargoArgs = $step[1]
      Write-Host ">> cargo $($cargoArgs -join ' ')    (step: $name)"
      & cargo @cargoArgs
      if ($LASTEXITCODE -ne 0) {
        $failedStep = "$name (exit code $LASTEXITCODE)"
        break
      }
    }
  } finally {
    Pop-Location
  }
  if ($failedStep) {
    Write-Host "error: tests FAILED after merging '$Branch': $failedStep"
    Write-Host "error: main was NOT pushed. Local main is at merge commit $afterMerge (previous main: $before)."
    Write-Host "       Fix the tests and re-run, or discard the local merge with: git -C `"$Repo`" reset --hard $before"
    exit 1
  }
  Write-Host "merge_agent: all required test suites passed"
}

if (-not $NoPush) {
  $pushCode = Invoke-Git $Repo @("push", "origin", "main")
  if ($pushCode -ne 0) {
    Write-Host "error: git push origin main failed (exit $pushCode); tests passed and local main is at $afterMerge."
    Write-Host "       Retry with: git -C `"$Repo`" push origin main"
    exit 1
  }
  Write-Host "merge_agent: pushed origin main ($afterMerge)"
} else {
  Write-Host "merge_agent: -NoPush set; origin main not updated"
}

if (-not $SkipReset -and $Worktree) {
  if (-not (Test-Path -LiteralPath $Worktree)) {
    Write-Host "warning: worktree $Worktree not found; skipping reset"
  } else {
    $wtStatus = Invoke-Git $Worktree @("status", "--porcelain") -Capture
    $wtDirty = @($wtStatus.Output | Where-Object { $_ -and $_.Trim() })
    $wtBranch = ((Invoke-Git $Worktree @("rev-parse", "--abbrev-ref", "HEAD") -Capture).Output | Select-Object -First 1)
    if ($wtStatus.Code -ne 0) {
      Write-Host "warning: git status failed in worktree $Worktree; skipping reset"
    } elseif ($wtDirty.Count -gt 0) {
      Write-Host "warning: worktree $Worktree has uncommitted changes; NOT resetting (review and clean it manually)"
    } elseif ($wtBranch -ne $Branch) {
      Write-Host "warning: worktree $Worktree is on '$wtBranch', not '$Branch'; NOT resetting"
    } else {
      $resetCode = Invoke-Git $Worktree @("reset", "--hard", "main")
      if ($resetCode -ne 0) {
        Write-Host "warning: reset of worktree $Worktree to main failed (exit $resetCode)"
      } else {
        Write-Host "merge_agent: worktree $Worktree reset to main"
      }
    }
  }
}

Write-Host "merge_agent: done (branch $Branch merged into main at $afterMerge)"
exit 0
