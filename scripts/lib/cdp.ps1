# Minimal Chrome DevTools Protocol client for the application's WebView2, used to read paint
# timings. The webview only listens when the app is started with
#   WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>
# which the scripts set for the processes they start; a normally started app has no debug port.

function Get-CdpPage([int]$Port, [int]$TimeoutMs = 15000) {
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    while ($watch.ElapsedMilliseconds -lt $TimeoutMs) {
        try {
            $targets = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/json/list" -TimeoutSec 2
            $page = $targets | Where-Object { $_.type -eq 'page' -and $_.url -like 'http*://tauri.localhost*' } | Select-Object -First 1
            if ($page) { return $page }
        } catch { }
        Start-Sleep -Milliseconds 25
    }
    $null
}

# Evaluates a JavaScript expression in the page and returns its value (promises are awaited).
function Invoke-CdpEval([string]$WebSocketUrl, [string]$Expression, [int]$TimeoutMs = 10000) {
    $socket = New-Object System.Net.WebSockets.ClientWebSocket
    $cancel = New-Object System.Threading.CancellationTokenSource $TimeoutMs
    try {
        $null = $socket.ConnectAsync([Uri]$WebSocketUrl, $cancel.Token).GetAwaiter().GetResult()
        $request = @{ id = 1; method = 'Runtime.evaluate'; params = @{ expression = $Expression; awaitPromise = $true; returnByValue = $true } } | ConvertTo-Json -Depth 5 -Compress
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($request)
        $null = $socket.SendAsync((New-Object System.ArraySegment[byte] -ArgumentList @(, $bytes)), 'Text', $true, $cancel.Token).GetAwaiter().GetResult()
        $buffer = New-Object byte[] 65536
        while ($true) {
            $text = New-Object System.Text.StringBuilder
            do {
                $segment = New-Object System.ArraySegment[byte] -ArgumentList @(, $buffer)
                $received = $socket.ReceiveAsync($segment, $cancel.Token).GetAwaiter().GetResult()
                [void]$text.Append([System.Text.Encoding]::UTF8.GetString($buffer, 0, $received.Count))
            } while (-not $received.EndOfMessage)
            $message = $text.ToString() | ConvertFrom-Json
            if ($message.id -eq 1) {
                if ($message.error) { throw "DevTools refused the script: $($message.error.message)" }
                if ($message.result.exceptionDetails) { throw "Page script failed: $($message.result.exceptionDetails.text)" }
                return $message.result.result.value
            }
        }
    } finally {
        $socket.Dispose()
        $cancel.Dispose()
    }
}
