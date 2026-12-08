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
# Add the Windows default table only when the caller enables Windows input options.
Replace-Contract '    punct: HashMap<char, Vec<String>>,' "    punct: HashMap<char, Vec<String>>,`n    windows_punct_enabled: bool,`n    windows_punct_custom: bool,`n    windows_idle_symbols: bool,"
Replace-Contract '            punct: default_punct(),' "            punct: default_punct(),`n            windows_punct_enabled: false,`n            windows_punct_custom: false,`n            windows_idle_symbols: false,"
Replace-Contract '        self.punct = map;' "        self.punct = map;`n        self.windows_punct_custom = true;"
Replace-Contract @'
            let typed = self.syls[touching][PUNCT_PREFIX.len()..].to_string();
            if self.key_scheme == 1 {
                // Key scheme 1 (Win11 Microsoft Bopomofo): no punctuation candidate table (`……`, `⋯⋯`, `——`, etc.)
                // and no half-to-full expansion; list only the typed mark.
'@ @'
            let typed = self.syls[touching][PUNCT_PREFIX.len()..].to_string();
            if self.key_scheme == 1 && !self.windows_mark_alternatives(&typed) {
                // Keep the original mark alone on paths without punctuation alternatives.
'@
Replace-Contract '            let from_half_punct = self.fixed.iter().any(|f| f.start == touching && f.end == touching + 1 && f.from_half_punct);' @'
            let from_half_punct = self.key_scheme == 0
                && self.fixed.iter().any(|f| f.start == touching && f.end == touching + 1 && f.from_half_punct);
'@
# Add reading and original-key items to the lexicon window opened by upstream.
Replace-Contract '    fn open_candidates_with_anchor(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {' "    fn open_candidates_with_anchor(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {`n        self.open_candidates_upstream(rows, anchor_start, max_l_cap);`n        self.decorate_windows_candidates();`n    }`n`n    fn open_candidates_upstream(&mut self, rows: Vec<Pred>, anchor_start: Option<usize>, max_l_cap: Option<usize>) {"
$content += "`n" + (Get-Content "$root/platform/input_windows.rs" -Raw)
Set-Content $engine $content -Encoding utf8NoBOM
Add-Content (Join-Path $CorePath 'src/ffi.rs') ("`n" + (Get-Content "$root/platform/input_windows_ffi.rs" -Raw))
