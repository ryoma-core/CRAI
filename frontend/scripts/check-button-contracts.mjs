import { readdir, readFile } from 'node:fs/promises'
import path from 'node:path'
import process from 'node:process'
import ts from 'typescript'

const root = path.resolve(process.cwd(), 'src')
const files = []

async function collect(directory) {
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const fullPath = path.join(directory, entry.name)
    if (entry.isDirectory()) await collect(fullPath)
    else if (/\.(?:tsx|jsx)$/.test(entry.name)) files.push(fullPath)
  }
}

await collect(root)

const failures = []
const mutationHandlers = [
  'pair', 'registerDirectory', 'registerGameProjectDirectory', 'revokeAgent',
  'linkTargetProject', 'createJob', 'sendConversationMessage',
  'createBlenderInteractiveReview', 'createBevyReloadCheck', 'promoteAsset',
  'createAssetRevision', 'updatePriority', 'approve', 'cancelJob',
  'createGrant', 'revokeGrant', 'verifyAudit', 'exportMemory',
  'dispatchReadyTasks', 'stopDagScheduler', 'cancelAgentRun', 'resumeAgentRun',
  'recoverStaleAgentRuns', 'attachCheckToRun', 'createTask', 'createPlan',
  'updateTask', 'scheduleTask', 'createSingleFileBatch', 'createBatch',
  'approveBatch', 'applyBatch', 'rollbackBatch', 'runCargoCheck',
  'rebuildProjection', 'reconcileProducerEvents', 'inspectAgentRun', 'loadAgentRuns', 'inspect', 'inspectImpact', 'loadPatchFile', 'loadBatch',
]
const assetControlHandlers = new Set([
  'pair', 'registerDirectory', 'registerGameProjectDirectory', 'revokeAgent',
  'linkTargetProject', 'createJob', 'sendConversationMessage',
  'createBlenderInteractiveReview', 'createBevyReloadCheck', 'promoteAsset',
  'createAssetRevision', 'updatePriority', 'approve', 'cancelJob',
])
const workspaceWriteHandlers = new Set([
  'dispatchReadyTasks', 'stopDagScheduler', 'cancelAgentRun', 'resumeAgentRun',
  'recoverStaleAgentRuns', 'attachCheckToRun', 'createTask', 'createPlan',
  'updateTask', 'scheduleTask', 'createSingleFileBatch', 'createBatch',
  'approveBatch', 'applyBatch', 'rollbackBatch',
])

function getAttribute(opening, sourceFile, name) {
  return opening.attributes.properties.find((attribute) =>
    ts.isJsxAttribute(attribute) && attribute.name.getText(sourceFile) === name,
  )
}

function addFailure(file, sourceFile, node, message) {
  const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1
  failures.push(path.relative(process.cwd(), file) + ':' + line + ': ' + message)
}

for (const file of files) {
  const source = await readFile(file, 'utf8')
  const sourceFile = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)

  function visit(node) {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const tagName = node.tagName.getText(sourceFile)
      const action = getAttribute(node, sourceFile, tagName === 'select' ? 'onChange' : 'onClick')
      const type = getAttribute(node, sourceFile, 'type')
      const disabled = getAttribute(node, sourceFile, 'disabled')
      const disabledExpression = disabled?.initializer?.getText(sourceFile) ?? ''

      if (tagName === 'button' && !action) {
        const typeValue = type?.initializer && ts.isStringLiteral(type.initializer) ? type.initializer.text : ''
        if (typeValue !== 'submit') {
          addFailure(file, sourceFile, node, 'button has no onClick handler and is not a submit button')
        } else if (path.basename(file) === 'AssetWorkspace.tsx' && !disabledExpression.includes('hasControlToken')) {
          addFailure(file, sourceFile, node, 'Asset Project creation must be disabled without CRAI_CONTROL_TOKEN')
        }
      }

      if ((tagName === 'button' || tagName === 'select') && action) {
        const expression = action.initializer?.getText(sourceFile) ?? ''
        const handler = mutationHandlers.find((name) => new RegExp('\\b' + name + '\\s*\\(').test(expression))
        if (handler) {
          let requiredGate = null
          if (assetControlHandlers.has(handler)) requiredGate = 'hasControlToken'
          else if (workspaceWriteHandlers.has(handler)) requiredGate = 'hasWorkspaceWriteGrant'
          else if (handler === 'runCargoCheck') requiredGate = 'hasProcessExecuteGrant'
          else if (handler === 'createGrant' || handler === 'revokeGrant' || handler === 'verifyAudit' || handler === 'exportMemory') requiredGate = 'controlTokenActive'
          else if (handler === 'rebuildProjection') requiredGate = 'canRebuildProjection'
          else if (handler === 'reconcileProducerEvents') requiredGate = 'canReconcileProducerEvents'

          if (requiredGate && !disabledExpression.includes(requiredGate)) {
            addFailure(file, sourceFile, node, handler + ' must be disabled unless ' + requiredGate + ' is available')
          }
          if (path.basename(file) === 'ProjectEngineeringPanel.tsx' && ['inspectAgentRun', 'loadAgentRuns', 'inspect', 'inspectImpact', 'loadPatchFile', 'loadBatch'].includes(handler) && !disabledExpression.includes('hasWorkspaceReadGrant')) {
            addFailure(file, sourceFile, node, handler + ' must be disabled unless a workspace.read Grant is available')
          }
          if (handler === 'verifyAudit' && !disabledExpression.includes('hasWorkspaceReadGrant')) {
            addFailure(file, sourceFile, node, 'verifyAudit must also require an active workspace.read Grant')
          }
          if ((handler === 'rebuildProjection' || handler === 'reconcileProducerEvents') &&
              !disabledExpression.includes('crai-control-token')) {
            addFailure(file, sourceFile, node, handler + ' must also require the CRAI control token')
          }
        }
      }
    }
    ts.forEachChild(node, visit)
  }

  visit(sourceFile)
}

if (failures.length > 0) {
  process.stderr.write('Frontend button contract checks failed (' + failures.length + '):\n' + failures.map((failure) => '- ' + failure).join('\n') + '\n')
  process.exitCode = 1
} else {
  process.stdout.write('PASS: checked ' + files.length + ' TSX/JSX files for button handlers and project authorization gates.\n')
}
