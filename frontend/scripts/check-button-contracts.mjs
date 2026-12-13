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
  'createAssetRevision', 'updatePriority', 'approve', 'cancelJob', 'createGrant', 'revokeGrant', 'verifyAudit',
  'dispatchReadyTasks', 'stopDagScheduler', 'cancelAgentRun', 'resumeAgentRun', 'recoverStaleAgentRuns',
  'attachCheckToRun', 'createTask', 'createPlan', 'updateTask', 'scheduleTask',
  'createSingleFileBatch', 'createBatch', 'approveBatch', 'applyBatch', 'rollbackBatch', 'runCargoCheck', 'rebuildProjection', 'reconcileProducerEvents',
]

function getAttribute(opening, sourceFile, name) {
  return opening.attributes.properties.find((attribute) =>
    ts.isJsxAttribute(attribute) && attribute.name.getText(sourceFile) === name,
  )
}

for (const file of files) {
  const source = await readFile(file, 'utf8')
  const sourceFile = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)

  function visit(node) {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const tagName = node.tagName.getText(sourceFile)
      const click = getAttribute(node, sourceFile, tagName === 'select' ? 'onChange' : 'onClick')
      const type = getAttribute(node, sourceFile, 'type')
      const disabled = getAttribute(node, sourceFile, 'disabled')

      if (tagName === 'button' && !click) {
        const typeValue = type?.initializer && ts.isStringLiteral(type.initializer) ? type.initializer.text : ''
        if (typeValue !== 'submit') {
          const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1
          failures.push(path.relative(process.cwd(), file) + ':' + line + ': button has no onClick handler and is not a submit button')
        } else if (path.basename(file) === 'AssetWorkspace.tsx') {
          const disabledExpression = disabled?.initializer?.getText(sourceFile) ?? ''
          const requiredGrant = mutatingHandler === 'runCargoCheck' ? 'hasProcessExecuteGrant' : mutatingHandler === 'rebuildProjection' ? 'canRebuildProjection' : mutatingHandler === 'reconcileProducerEvents' ? 'canReconcileProducerEvents' : ['dispatchReadyTasks', 'stopDagScheduler', 'cancelAgentRun', 'resumeAgentRun', 'recoverStaleAgentRuns', 'attachCheckToRun', 'createTask', 'createPlan', 'updateTask', 'scheduleTask', 'createSingleFileBatch', 'createBatch', 'approveBatch', 'applyBatch', 'rollbackBatch'].includes(mutatingHandler) ? 'hasWorkspaceWriteGrant' : null
          const hasRequiredGate = requiredGrant ? disabledExpression.includes(requiredGrant) : disabledExpression.includes('hasControlToken') || disabledExpression.includes('controlTokenActive')
          if (!hasRequiredGate) {
            const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1
            failures.push(path.relative(process.cwd(), file) + ':' + line + ': Asset Project creation must be disabled without CRAI_CONTROL_TOKEN')
          }
        }
      }

      if ((tagName === 'button' || tagName === 'select') && click) {
        const expression = click.initializer?.getText(sourceFile) ?? ''
        const mutatingHandler = mutationHandlers.find((handler) => new RegExp('\\b' + handler + '\\s*\\(').test(expression))
        if (mutatingHandler) {
          const disabledExpression = disabled?.initializer?.getText(sourceFile) ?? ''
          if (!disabledExpression.includes('hasControlToken')) {
            const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1
            failures.push(path.relative(process.cwd(), file) + ':' + line + ': ' + mutatingHandler + ' control is not disabled without CRAI_CONTROL_TOKEN')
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
  process.stdout.write('PASS: checked ' + files.length + ' TSX/JSX files for button handlers and Asset Studio authorization gating.\n')
}
