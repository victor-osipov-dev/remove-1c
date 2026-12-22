param(
    [Parameter(Mandatory = $true)][string]$Base,
    [string]$Query = "",
    [string]$QueryFile = "",
    [string]$Output = "",
    [int]$MaxRows = 0,
    [string]$User = "",
    [string]$Password = ""
)

# Reference-query oracle: runs a 1C query against a real file infobase
# through V83.COMConnector and prints the resulting cells. Useful for
# differential checks of remove-1c's query engine against real 1C.
#
# 1C registers V83.COMConnector only in the 32-bit (WOW6432Node) registry on
# Windows when the 32-bit client is installed, so a 64-bit PowerShell first
# relaunches this script under SysWOW64 PowerShell.
# Note: some installs (e.g. the training `1cv8t` package) register only the
# V83.COMConnector ProgID without a CLSID (or ship no COM connector DLL); the
# script reports that explicitly before trying to create the COM object.
if ([Environment]::Is64BitProcess) {
    $tempQuery = $null
    if (-not $QueryFile) {
        if (-not $Query) {
            [Console]::Error.WriteLine("either -Query or -QueryFile is required")
            exit 2
        }
        $tempQuery = [IO.Path]::Combine([IO.Path]::GetTempPath(), "remove1c_com_oracle_" + [Guid]::NewGuid().ToString("N") + ".txt")
        [IO.File]::WriteAllText($tempQuery, $Query, (New-Object Text.UTF8Encoding($false)))
        $QueryFile = $tempQuery
    }
    $outputFile = $Output
    if (-not $outputFile) {
        $outputFile = [IO.Path]::Combine([IO.Path]::GetTempPath(), "remove1c_com_oracle_" + [Guid]::NewGuid().ToString("N") + ".out")
    }
    $argList = @(
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $PSCommandPath,
        "-Base", $Base, "-QueryFile", $QueryFile, "-Output", $outputFile,
        "-MaxRows", [string]$MaxRows
    )
    if ($User) { $argList += @("-User", $User) }
    if ($Password) { $argList += @("-Password", $Password) }
    $p = Start-Process -FilePath (Join-Path $env:WINDIR "SysWOW64\WindowsPowerShell\v1.0\powershell.exe") `
        -ArgumentList $argList -PassThru -WindowStyle Hidden
    if (-not $p.WaitForExit(300000)) {
        try { $p.Kill() } catch {}
        [Console]::Error.WriteLine("COM oracle timed out")
        exit 124
    }
    if (Test-Path -LiteralPath $outputFile) {
        [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
        Get-Content -LiteralPath $outputFile -Encoding UTF8
        if (-not $Output) { Remove-Item -LiteralPath $outputFile -ErrorAction SilentlyContinue }
    }
    if ($tempQuery) { Remove-Item -LiteralPath $tempQuery -ErrorAction SilentlyContinue }
    exit $p.ExitCode
}

$ErrorActionPreference = "Stop"
$lines = New-Object System.Collections.Generic.List[string]
$exitCode = 0
try {
    if (-not $QueryFile) {
        if (-not $Query) { throw "either -Query or -QueryFile is required" }
        $QueryFile = [IO.Path]::Combine([IO.Path]::GetTempPath(), "remove1c_com_oracle_" + [Guid]::NewGuid().ToString("N") + ".txt")
        [IO.File]::WriteAllText($QueryFile, $Query, (New-Object Text.UTF8Encoding($false)))
        $tempQuery = $QueryFile
    } else {
        $tempQuery = $null
    }
    $queryText = [IO.File]::ReadAllText($QueryFile, [Text.Encoding]::UTF8)
    # Give a clear diagnostic when the COM connector is not registered (for
    # example a training-only 1cv8t install has the ProgID but no CLSID).
    $progIdKey = 'Registry::HKEY_CLASSES_ROOT\V83.COMConnector\CLSID'
    $clsid = $null
    if (Test-Path -LiteralPath $progIdKey) {
        $clsid = [string](Get-ItemProperty -LiteralPath $progIdKey).'(default)'
    }
    if (-not $clsid -or -not (Test-Path -LiteralPath "Registry::HKEY_CLASSES_ROOT\CLSID\$clsid")) {
        throw "V83.COMConnector is not registered (missing CLSID mapping under HKCR\V83.COMConnector or missing CLSID entry); use a 1C install with the COM connector"
    }
    $connector = New-Object -ComObject V83.COMConnector
    $connect = 'File="' + $Base.Replace('"', '""') + '";'
    if ($User) { $connect += 'Usr="' + $User.Replace('"', '""') + '";' }
    if ($Password) { $connect += 'Pwd="' + $Password.Replace('"', '""') + '";' }
    $conn = $connector.Connect($connect)
    $qr = $conn.NewObject("Запрос")
    $qr.Текст = $queryText
    $result = $qr.Выполнить()
    $sel = $result.Выбрать()
    $rows = 0
    while ($sel.Следующий()) {
        $rows++
        if ($MaxRows -gt 0 -and $rows -gt $MaxRows) { break }
        $vals = @()
        for ($i = 0; $i -lt 256; $i++) {
            try {
                $v = $sel.Получить($i)
            } catch {
                break
            }
            if ($null -eq $v -or ($v -is [System.DBNull])) {
                $vals += "NULL"
            } else {
                $vals += [string]$v
            }
        }
        $lines.Add(($vals -join " | "))
    }
    $lines.Add("ROWS: " + $rows)
} catch {
    $lines.Add("ERROR: " + $_.Exception.Message)
    $exitCode = 1
} finally {
    if ($tempQuery) { Remove-Item -LiteralPath $tempQuery -ErrorAction SilentlyContinue }
}
$text = ($lines -join "`n") + "`n"
if ($Output) {
    [IO.File]::WriteAllText($Output, $text, (New-Object Text.UTF8Encoding($false)))
} else {
    [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
    [Console]::Out.Write($text)
}
exit $exitCode
