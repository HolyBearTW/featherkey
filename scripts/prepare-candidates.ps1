#Requires -Version 7
param([Parameter(Mandatory)][string]$CorePath)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$engine = Join-Path $CorePath 'src/engine.rs'
$content = (Get-Content $engine -Raw).Replace("`r`n","`n")
function Replace-Contract([string]$old, [string]$replacement, [int]$count = 1) {
    $old = $old.Replace("`r`n","`n")
    $replacement = $replacement.Replace("`r`n","`n")
    if ([regex]::Matches($script:content,[regex]::Escape($old)).Count -ne $count) {
        throw "Upstream candidate anchor contract changed: $old"
    }
    $script:content = $script:content.Replace($old,$replacement)
}
# Windows adds items to the list upstream opened (platform/input_windows.rs `decorate_windows_candidates`).
Replace-Contract '    fn open_candidates_with_anchor(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {' "    fn open_candidates_with_anchor(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {`n        self.open_candidates_upstream(rows, anchor_start, max_l_cap);`n        self.decorate_windows_candidates();`n    }`n`n    fn open_candidates_upstream(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {"
$content += "`n" + (Get-Content "$root/platform/input_windows.rs" -Raw)
Set-Content $engine $content -Encoding utf8NoBOM
Add-Content (Join-Path $CorePath 'src/ffi.rs') ("`n" + (Get-Content "$root/platform/input_windows_ffi.rs" -Raw))
