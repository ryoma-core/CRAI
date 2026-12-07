[CmdletBinding()]
param(
    [ValidateRange(1,65535)][int]$DevToolsPort = 9222,
    [Parameter(Mandatory=$true)][string]$ProjectId,
    [Parameter(Mandatory=$true)][string]$WorkspaceTestFilePath,
    [switch]$ConfirmDisposableWorkspace,
    [ValidateRange(10,180)][int]$TimeoutSeconds = 90,
    [string]$OutputPath = '.\artifacts\workspace-write-browser-e2e.json'
)

$ErrorActionPreference = 'Stop'
if (-not $ConfirmDisposableWorkspace) {
    throw 'Refusing workspace writes without -ConfirmDisposableWorkspace. Use a dedicated disposable CRAI project and a file beneath .crai-e2e/.'
}
$normalizedPath = $WorkspaceTestFilePath.Replace('\','/').TrimStart('/')
if (-not $normalizedPath.StartsWith('.crai-e2e/',[StringComparison]::OrdinalIgnoreCase) -or $normalizedPath.Split('/') -contains '..') {
    throw 'WorkspaceTestFilePath must be a project-relative path beneath .crai-e2e/ and must not contain traversal segments.'
}
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }

$base = "http://127.0.0.1:$DevToolsPort"
$targets = @(Invoke-RestMethod -Method Get -Uri "$base/json/list" -TimeoutSec 5)
$page = $targets | Where-Object { $_.type -eq 'page' -and $_.url -match 'localhost|127\.0\.0\.1' } | Select-Object -First 1
if (-not $page -or -not $page.webSocketDebuggerUrl) {
    throw "No CRAI browser page found. Start Edge/Chrome with --remote-debugging-port=$DevToolsPort and open the disposable project's Engineering workspace."
}
$socket = [System.Net.WebSockets.ClientWebSocket]::new()
$cancel = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($TimeoutSeconds))
$script:commandId = 0
function Send-CdpCommand([string]$Method,[hashtable]$Params) {
    $script:commandId++
    $id = $script:commandId
    $message = @{ id=$id; method=$Method; params=$Params } | ConvertTo-Json -Depth 10 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes($message)
    $segment = [ArraySegment[byte]]::new($bytes)
    $socket.SendAsync($segment,[System.Net.WebSockets.WebSocketMessageType]::Text,$true,$cancel.Token).GetAwaiter().GetResult()
    while ($true) {
        $buffer = New-Object byte[] 65536
        $received = [ArraySegment[byte]]::new($buffer)
        $stream = [IO.MemoryStream]::new()
        do {
            $result = $socket.ReceiveAsync($received,$cancel.Token).GetAwaiter().GetResult()
            if ($result.MessageType -eq [System.Net.WebSockets.WebSocketMessageType]::Close) { throw 'Browser DevTools socket closed.' }
            $stream.Write($buffer,0,$result.Count)
        } while (-not $result.EndOfMessage)
        $record = [Text.Encoding]::UTF8.GetString($stream.ToArray()) | ConvertFrom-Json
        if ($record.id -eq $id) {
            if ($record.error) { throw "CDP $Method failed: $($record.error.message)" }
            return $record.result
        }
    }
}
try {
    $socket.ConnectAsync([Uri]$page.webSocketDebuggerUrl,$cancel.Token).GetAwaiter().GetResult()
    Send-CdpCommand 'Runtime.enable' @{} | Out-Null
    $projectLiteral = ConvertTo-Json -InputObject $ProjectId -Compress
    $pathLiteral = ConvertTo-Json -InputObject $normalizedPath -Compress
    $expression = @"
(async function () {
  const projectId = $projectLiteral;
  const filePath = $pathLiteral;
  const panel = document.querySelector('.project-engineering-panel');
  if (!panel) throw new Error('Project Engineering panel is not mounted. Open the selected disposable project workspace first.');
  const patchDetails = panel.querySelector('details.project-engineering-patch');
  if (!patchDetails) throw new Error('Patch Batch UI is not present.');
  patchDetails.open = true;
  const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
  const waitFor = async (predicate, label, timeout = 12000) => {
    const start = Date.now();
    while (Date.now() - start < timeout) {
      const value = predicate();
      if (value) return value;
      await wait(100);
    }
    throw new Error('Timed out waiting for ' + label);
  };
  const setValue = (node, value) => {
    const proto = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(node, value);
    node.dispatchEvent(new Event('input', { bubbles: true }));
    node.dispatchEvent(new Event('change', { bubbles: true }));
  };
  const labelControl = (prefix, selector) => {
    const label = Array.from(patchDetails.querySelectorAll('label')).find(item => item.innerText.trim().startsWith(prefix));
    return label ? label.querySelector(selector) : null;
  };
  const readFile = async () => {
    const response = await fetch('/api/projects/' + encodeURIComponent(projectId) + '/file?path=' + encodeURIComponent(filePath), { credentials: 'same-origin', cache: 'no-store' });
    const body = await response.json();
    if (!response.ok) throw new Error('Workspace file read failed with HTTP ' + response.status + ': ' + (body.error || 'unknown error'));
    if (typeof body.content !== 'string') throw new Error('Workspace file API did not return content.');
    return body.content;
  };
  const original = await readFile();
  const runSuffix = crypto.randomUUID();
  const firstBatchTitle = 'CRAI disposable workspace write E2E ' + runSuffix;
  const secondBatchTitle = 'CRAI disposable workspace write E2E successor ' + runSuffix;
  const marker = '// CRAI disposable Browser E2E ' + runSuffix;
  const proposed = original + (original.endsWith('\n') ? '' : '\n') + marker + '\n';
  const title = labelControl('패치 묶음 이름', 'input');
  const pathInput = labelControl('프로젝트 기준 파일 경로', 'input');
  if (!title || !pathInput) throw new Error('Patch Batch title/path controls were not found.');
  setValue(title, firstBatchTitle);
  setValue(pathInput, filePath);
  const loadButton = Array.from(patchDetails.querySelectorAll('button')).find(button => button.textContent.includes('현재 파일 불러오기'));
  if (!loadButton) throw new Error('Load current file button was not found.');
  loadButton.click();
  await waitFor(() => {
    const area = labelControl('변경할 전체 파일 내용', 'textarea');
    return area && area.value === original ? area : null;
  }, 'workspace file content to load');
  const contentArea = labelControl('변경할 전체 파일 내용', 'textarea');
  setValue(contentArea, proposed);
  const createButton = Array.from(patchDetails.querySelectorAll('button')).find(button => button.textContent.includes('단일 파일 변경안 만들기'));
  if (!createButton) throw new Error('Create single-file Patch Batch button was not found.');
  createButton.click();
  await waitFor(() => {
    const state = panel.querySelector('.project-engineering-batch-state');
    return state && state.querySelector('code') && state.querySelector('strong')?.textContent.trim() === 'proposed' ? state : null;
  }, 'proposed Patch Batch');
  const batchId = panel.querySelector('.project-engineering-batch-state code').textContent.trim();
  const buttonByText = text => Array.from(patchDetails.querySelectorAll('button')).find(button => button.textContent.trim() === text);
  const approve = buttonByText('승인');
  if (!approve || approve.disabled) throw new Error('Approve button is missing or disabled.');
  approve.click();
  await waitFor(() => panel.querySelector('.project-engineering-batch-state strong')?.textContent.trim() === 'approved', 'approved Patch Batch');
  let confirmMode = 'cancel';
  const originalConfirm = window.confirm;
  window.confirm = () => confirmMode === 'apply' || confirmMode === 'rollback';
  try {
    const apply = buttonByText('변경 적용');
    if (!apply || apply.disabled) throw new Error('Apply button is missing or disabled.');
    apply.click();
    await wait(400);
    const afterCancelledApply = await readFile();
    const statusAfterCancel = panel.querySelector('.project-engineering-batch-state strong')?.textContent.trim();
    if (afterCancelledApply !== original || statusAfterCancel !== 'approved') {
      throw new Error('Apply cancellation did not preserve original bytes and approved state.');
    }
    confirmMode = 'apply';
    apply.click();
    await waitFor(() => panel.querySelector('.project-engineering-batch-state strong')?.textContent.trim() === 'applied', 'applied Patch Batch');
    const appliedContent = await readFile();
    if (appliedContent !== proposed) throw new Error('Applied workspace bytes do not match the proposed content.');

    // Apply a second approved batch to the same disposable file. The first
    // batch's rollback must refuse to overwrite these newer bytes.
    const firstBatchId = batchId;
    setValue(title, secondBatchTitle);
    loadButton.click();
    await waitFor(() => {
      const area = labelControl('변경할 전체 파일 내용', 'textarea');
      return area && area.value === proposed ? area : null;
    }, 'successor baseline file content');
    const secondMarker = '// CRAI disposable Browser E2E successor ' + crypto.randomUUID();
    const secondProposed = proposed + secondMarker + '\n';
    setValue(contentArea, secondProposed);
    createButton.click();
    await waitFor(() => {
      const state = panel.querySelector('.project-engineering-batch-state');
      return state && state.querySelector('code') && state.querySelector('code').textContent.trim() !== firstBatchId && state.querySelector('strong')?.textContent.trim() === 'proposed' ? state : null;
    }, 'successor Patch Batch');
    const secondBatchId = panel.querySelector('.project-engineering-batch-state code').textContent.trim();
    const secondApprove = buttonByText('승인');
    if (!secondApprove || secondApprove.disabled) throw new Error('Successor approve button is missing or disabled.');
    secondApprove.click();
    await waitFor(() => panel.querySelector('.project-engineering-batch-state strong')?.textContent.trim() === 'approved', 'successor approval');
    const secondApply = buttonByText('변경 적용');
    if (!secondApply || secondApply.disabled) throw new Error('Successor apply button is missing or disabled.');
    confirmMode = 'apply';
    secondApply.click();
    await waitFor(() => panel.querySelector('.project-engineering-batch-state strong')?.textContent.trim() === 'applied', 'successor apply');
    if (await readFile() !== secondProposed) throw new Error('Successor batch did not write the expected bytes.');

    const selectBatch = async titleText => {
      const entry = Array.from(panel.querySelectorAll('.project-engineering-batch-list button')).find(button => button.innerText.includes(titleText));
      if (!entry) throw new Error('Patch Batch history entry not found: ' + titleText);
      entry.click();
      await wait(150);
    };
    await selectBatch(firstBatchTitle);
    confirmMode = 'rollback';
    const staleRollback = buttonByText('변경 되돌리기');
    if (!staleRollback || staleRollback.disabled) throw new Error('Original batch rollback button is missing or disabled.');
    staleRollback.click();
    await waitFor(() => panel.querySelector('.project-engineering-error')?.textContent.trim(), 'stale-hash rollback rejection');
    if (await readFile() !== secondProposed) throw new Error('Stale rollback overwrote a newer file revision.');
    const staleRollbackRejected = true;

    await selectBatch(secondBatchTitle);
    const rollbackSuccessor = buttonByText('변경 되돌리기');
    if (!rollbackSuccessor || rollbackSuccessor.disabled) throw new Error('Successor rollback button is missing or disabled.');
    rollbackSuccessor.click();
    await wait(300);
    await waitFor(() => panel.querySelector('.project-engineering-result')?.textContent.includes('rolled_back'), 'successor rollback');
    if (await readFile() !== proposed) throw new Error('Successor rollback did not restore the first applied revision.');

    await selectBatch(firstBatchTitle);
    const rollback = buttonByText('변경 되돌리기');
    if (!rollback || rollback.disabled) throw new Error('Original batch recovery rollback button is missing or disabled.');
    rollback.click();
    await wait(300);
    await waitFor(() => panel.querySelector('.project-engineering-result')?.textContent.includes('rolled_back'), 'original rollback recovery');
    const restoredContent = await readFile();
    if (restoredContent !== original) throw new Error('Final rollback did not restore the exact original file bytes.');
    const refresh = buttonByText('상태 새로고침');
    if (refresh) {
      refresh.click();
      await wait(300);
    }
    const auditResponse = await fetch('/api/projects/' + encodeURIComponent(projectId) + '/execution-audit/verify', { credentials: 'same-origin', cache: 'no-store' });
    const auditBody = await auditResponse.json().catch(() => null);
    if (!auditResponse.ok || auditBody?.valid !== true) {
      throw new Error('Project execution audit verification failed: HTTP ' + auditResponse.status + ', valid=' + String(auditBody?.valid));
    }
    return {
      result: 'PASS',
      project_id: projectId,
      test_file: filePath,
      batch_id: batchId,
      checks: {
        approval: true,
        apply_confirmation_cancelled_without_write: true,
        apply: true,
        applied_bytes_match_proposal: true,
        stale_hash_rollback_rejected_without_overwrite: staleRollbackRejected,
        successor_rollback_recovered_previous_revision: true,
        rollback: true,
        original_bytes_restored: true,
        audit_verify_valid: auditBody.valid === true
      },
      audit: { status: auditResponse.status, body: auditBody },
      limitation: 'Run only against a disposable project with a project-scoped workspace.write grant. This exercises the actual Project Engineering browser controls; it does not substitute for process-crash or filesystem fault-injection tests.'
    };
  } finally {
    window.confirm = originalConfirm;
  }
})()
"@
    $evaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$expression; returnByValue=$true; awaitPromise=$true }
    if ($evaluation.exceptionDetails) { throw "Workspace Browser E2E JavaScript failed: $($evaluation.exceptionDetails.text)" }
    $report = $evaluation.result.value
    if (-not $report -or $report.result -ne 'PASS') { throw 'Workspace Browser E2E returned no PASS report.' }
    $fullPath = [IO.Path]::GetFullPath($OutputPath)
    $directory = [IO.Path]::GetDirectoryName($fullPath)
    if ($directory) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $fullPath -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    Write-Host "PASS: disposable workspace approval/apply/rollback Browser E2E. Report: $fullPath"
}
finally {
    if ($socket.State -eq [System.Net.WebSockets.WebSocketState]::Open) {
        $socket.CloseAsync([System.Net.WebSockets.WebSocketCloseStatus]::NormalClosure,'complete',$cancel.Token).GetAwaiter().GetResult()
    }
    $socket.Dispose()
    $cancel.Dispose()
}
