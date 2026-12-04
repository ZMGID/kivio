/* global process */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { parse as parseCss } from 'postcss'
import ts from 'typescript'

const DEFAULT_CONFIG = JSON.parse(fs.readFileSync(
  path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'architecture-boundaries.json'), 'utf8',
))
const TYPESCRIPT_SOURCE = /\.[cm]?tsx?$/
const STYLESHEET_SOURCE = /\.css$/i
const TEST_SOURCE = /\.(test|spec)\.[^.]+$/
const SCROLLBAR_PROPERTY = /^scrollbar-(?:width|color)$/i

function matchesPath(pattern, file) {
  return pattern.endsWith('/**')
    ? file.startsWith(pattern.slice(0, -2))
    : file === pattern
}

function walk(directory) {
  return fs.readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(directory, entry.name)
    if (entry.isDirectory()) return walk(full)
    if (TEST_SOURCE.test(entry.name)) return []
    return TYPESCRIPT_SOURCE.test(entry.name) || STYLESHEET_SOURCE.test(entry.name) ? [full] : []
  })
}

function moduleSpecifiers(file) {
  const source = ts.createSourceFile(file, fs.readFileSync(file, 'utf8'), ts.ScriptTarget.Latest, true)
  const found = []
  const record = (specifier, type, node) => found.push({
    specifier, type,
    line: source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1,
  })
  function visit(node) {
    if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier && ts.isStringLiteral(node.moduleSpecifier)) {
      const typeOnly = ts.isImportDeclaration(node)
        ? node.importClause?.isTypeOnly || (!node.importClause?.name && node.importClause?.namedBindings && ts.isNamedImports(node.importClause.namedBindings)
          && node.importClause.namedBindings.elements.length > 0
          && node.importClause.namedBindings.elements.every((element) => element.isTypeOnly))
        : node.isTypeOnly || (node.exportClause && ts.isNamedExports(node.exportClause)
          && node.exportClause.elements.length > 0
          && node.exportClause.elements.every((element) => element.isTypeOnly))
      record(node.moduleSpecifier.text, typeOnly ? 'type-only' : ts.isExportDeclaration(node) ? 're-export' : 'runtime', node)
    }
    if (
      ts.isCallExpression(node)
      && node.expression.kind === ts.SyntaxKind.ImportKeyword
      && node.arguments.length >= 1
      && (ts.isStringLiteral(node.arguments[0]) || ts.isNoSubstitutionTemplateLiteral(node.arguments[0]))
    ) {
      record(node.arguments[0].text, 'dynamic', node)
    }
    if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
      record(node.argument.literal.text, 'type-only', node)
    }
    ts.forEachChild(node, visit)
  }
  visit(source)
  return found
}

function compilerOptions(root) {
  const configPath = path.join(root, 'tsconfig.json')
  if (!fs.existsSync(configPath)) return { moduleResolution: ts.ModuleResolutionKind.Bundler }
  const loaded = ts.readConfigFile(configPath, ts.sys.readFile)
  if (loaded.error) throw new Error(ts.flattenDiagnosticMessageText(loaded.error.messageText, '\n'))
  return ts.parseJsonConfigFileContent(loaded.config, ts.sys, root).options
}

function relativeFile(root, file) {
  return path.relative(root, file).replaceAll('\\', '/')
}

function moduleInfo(rel, config = DEFAULT_CONFIG) {
  if (!rel.startsWith('src/') && !rel.startsWith('extensions/')) return null
  const matches = (config.modules ?? []).filter((module) => module.paths?.some((pattern) => matchesPath(pattern, rel)) && !module.exclude?.includes(rel))
  if (matches.length > 1) throw new Error(`Ambiguous Module mapping for ${rel}: ${matches.map((module) => module.name).join(', ')}`)
  if (matches.length === 0) return null
  const module = matches[0]
  return {
    name: module.name,
    role: module.role,
    public: rel.startsWith(`src/${module.name}/public/`),
    checkStaticTypeCycles: module.checkStaticTypeCycles,
  }
}

/** Every resolved local TS import/re-export/dynamic-literal edge, including same-module edges. */
function scanDependencies(root) {
  const roots = ['src', 'extensions'].map(dir => path.join(root, dir)).filter(dir => fs.existsSync(dir))
  const options = compilerOptions(root)
  const edges = new Map()
  const sourceFiles = roots.flatMap(walk)
  const sources = sourceFiles.filter(file => TYPESCRIPT_SOURCE.test(file))
  const files = new Set(sources.map(file => relativeFile(root, file)))
  for (const source of sources) {
    for (const { specifier, type, line } of moduleSpecifiers(source)) {
      const bareSpecifier = specifier.split('?')[0]
      const resolved = ts.resolveModuleName(bareSpecifier, source, options, ts.sys).resolvedModule?.resolvedFileName
      if (!resolved || resolved.includes('/node_modules/') || resolved.includes('\\node_modules\\')) continue
      const rewritten = path.resolve(resolved.replace(/\.d\.[cm]?ts$/, '.ts'))
      const target = !fs.existsSync(rewritten) && fs.existsSync(resolved) ? path.resolve(resolved) : rewritten
      if (!roots.some(dir => target.startsWith(`${dir}${path.sep}`))) continue
      const edge = {
        source: relativeFile(root, source),
        target: relativeFile(root, target),
        type,
        line,
        specifier,
      }
      files.add(edge.target)
      edges.set(`${edge.source}:${line} -> ${edge.target} (${type})`, edge)
    }
  }
  return {
    files: [...files].sort(),
    edges: [...edges.values()].sort((a, b) => `${a.source}:${a.target}:${a.type}`.localeCompare(`${b.source}:${b.target}:${b.type}`)),
    stylesheets: sourceFiles.filter(file => STYLESHEET_SOURCE.test(file)),
  }
}

function scrollbarViolations(root, stylesheets) {
  const violations = []
  for (const file of stylesheets) {
    const source = relativeFile(root, file)
    const css = parseCss(fs.readFileSync(file, 'utf8'), { from: file })
    css.walkDecls(SCROLLBAR_PROPERTY, declaration => {
      const { line, column } = declaration.source.start
      violations.push({ kind: 'scrollbar_property', source, line, column, property: declaration.prop.toLowerCase() })
    })
  }
  return violations
}

function isPublicInterfaceEdge(edge) {
  return /^src\/[^/]+\/public\/[^/]+\.[cm]?[jt]sx?$/.test(edge.target)
}

function directViolation(owners, edge, config) {
  const source = owners.get(edge.source)
  const target = owners.get(edge.target)
  if (!source || !target || source.name === target.name) return null
  if (source.role === 'composition' && config.modules.some((module) =>
    module.name === source.name && module.paths.includes(edge.source))) return null

  const targetIsFeature = target.role === 'feature'
  if (source.role === 'adapter' && targetIsFeature) return 'adapter_to_feature'
  if ((source.role === 'foundation' || source.role === 'shared-ui') && targetIsFeature) return 'shared_to_feature'
  if (source.public && targetIsFeature) return 'public_reverse_dependency'
  if (targetIsFeature && !isPublicInterfaceEdge(edge)) return 'deep_feature_import'
  return null
}

function stronglyConnectedComponents(nodes, adjacency) {
  let index = 0
  const indices = new Map()
  const lowLinks = new Map()
  const stack = []
  const onStack = new Set()
  const components = []

  function connect(node) {
    indices.set(node, index)
    lowLinks.set(node, index)
    index += 1
    stack.push(node)
    onStack.add(node)

    for (const next of adjacency.get(node) ?? []) {
      if (!indices.has(next)) {
        connect(next)
        lowLinks.set(node, Math.min(lowLinks.get(node), lowLinks.get(next)))
      } else if (onStack.has(next)) {
        lowLinks.set(node, Math.min(lowLinks.get(node), indices.get(next)))
      }
    }

    if (lowLinks.get(node) !== indices.get(node)) return
    const component = []
    while (stack.length > 0) {
      const member = stack.pop()
      onStack.delete(member)
      component.push(member)
      if (member === node) break
    }
    components.push(component.sort())
  }

  for (const node of [...nodes].sort()) if (!indices.has(node)) connect(node)
  return components
}

function fileCycleComponents(edges) {
  const adjacency = new Map()
  for (const { source, target } of edges) {
    const targets = adjacency.get(source) ?? new Set()
    targets.add(target)
    adjacency.set(source, targets)
  }
  return stronglyConnectedComponents(adjacency.keys(), adjacency)
    .filter(members => members.length > 1 || adjacency.get(members[0])?.has(members[0]))
}

function crossFeatureCycles(owners, edges) {
  return fileCycleComponents(edges)
    .filter((component) => {
      const featureDomains = component
        .map((file) => owners.get(file))
        .filter((info) => info?.role === 'feature')
        .map((info) => info.name)
      return new Set(featureDomains).size > 1
    })
    .map((component) => ({
      kind: 'cross_feature_cycle',
      source: component[0],
      target: component[0],
      cycle: component,
    }))
}

function moduleCycles(owners, edges) {
  const byPair = new Map()
  const adjacency = new Map()
  const nodes = new Set()
  for (const edge of edges) {
    const source = owners.get(edge.source)
    const target = owners.get(edge.target)
    if (!source || !target || source.name === target.name) continue
    nodes.add(source.name)
    nodes.add(target.name)
    const pair = `${source.name} -> ${target.name}`
    if (!byPair.has(pair)) byPair.set(pair, edge)
    const targets = adjacency.get(source.name) ?? new Set()
    targets.add(target.name)
    adjacency.set(source.name, targets)
  }
  const witnessFor = (members) => {
    const allowed = new Set(members)
    for (const start of members) {
      const visit = (current, visited, route) => {
        for (const next of [...(adjacency.get(current) ?? [])].filter((value) => allowed.has(value)).sort()) {
          if (next === start && route.length > 1) return [...route, start]
          if (visited.has(next)) continue
          const result = visit(next, new Set([...visited, next]), [...route, next])
          if (result) return result
        }
        return null
      }
      const route = visit(start, new Set([start]), [start])
      if (route) return {
        cycle: route,
        witness: route.slice(0, -1).map((module, index) => byPair.get(`${module} -> ${route[index + 1]}`)),
      }
    }
    throw new Error(`No witness for Module SCC: ${members.join(', ')}`)
  }
  return stronglyConnectedComponents(nodes, adjacency)
    .filter((members) => members.length > 1)
    .map((modules) => ({ kind: 'module_cycle', modules, ...witnessFor(modules) }))
}

function violationKey(violation) {
  if (violation.kind === 'eager_import_cycle' || violation.kind === 'static_type_import_cycle') {
    return `${violation.kind}:${violation.files.join(',')}`
  }
  if (violation.kind === 'module_cycle') return `module_cycle:${violation.modules.join(',')}`
  if (violation.kind === 'scrollbar_property') {
    return `scrollbar_property:${violation.source}:${violation.line}:${violation.column}:${violation.property}`
  }
  return `${violation.kind ?? 'deep_feature_import'}:${violation.source} -> ${violation.target}`
}

export function newViolations(root, config) {
  const policy = { ...DEFAULT_CONFIG, ...config }
  const baseline = new Set((policy.existingViolations ?? []).map(violationKey))
  const { files, edges: detailedEdges, stylesheets } = scanDependencies(root)
  const owners = new Map(files.map(file => [file, moduleInfo(file, policy)]))
  const pairs = new Map()
  for (const { source, target } of detailedEdges) {
    pairs.set(`${source} -> ${target}`, { source, target })
  }
  const edges = [...pairs.values()]
  const unknown = files.filter((file) => !owners.get(file))
    .map((file) => ({ kind: 'unknown_module_path', source: file, target: file }))
  const direct = edges.flatMap((edge) => {
    const kind = directViolation(owners, edge, policy)
    return kind ? [{ kind, ...edge }] : []
  })
  // Cross-module cycles already have a module-level diagnostic and import witness.
  const internalImports = detailedEdges.filter(edge => {
    const owner = owners.get(edge.source)
    return edge.type !== 'dynamic' && owner && owner.name === owners.get(edge.target)?.name
  })
  const eagerCycles = fileCycleComponents(internalImports.filter(edge => edge.type !== 'type-only'))
    .map(files => ({ kind: 'eager_import_cycle', files }))
  const eagerFiles = new Set(eagerCycles.map(({ files }) => files.join(',')))
  const checkedTypeImports = internalImports.filter(edge => owners.get(edge.source).checkStaticTypeCycles)
  const staticTypeCycles = fileCycleComponents(checkedTypeImports)
    .filter(files => !eagerFiles.has(files.join(',')))
    .map(files => {
      const members = new Set(files)
      const witness = checkedTypeImports.filter(({ source, target, type }) =>
        type === 'type-only' && members.has(source) && members.has(target))
      return { kind: 'static_type_import_cycle', files, witness }
    })
  return [
    ...unknown, ...direct, ...eagerCycles, ...staticTypeCycles,
    ...crossFeatureCycles(owners, edges), ...moduleCycles(owners, detailedEdges),
    ...scrollbarViolations(root, stylesheets),
  ]
    .filter((violation) => !baseline.has(violationKey(violation)))
    .sort((a, b) => violationKey(a).localeCompare(violationKey(b)))
}

export function formatViolation(violation) {
  if (violation.kind === 'eager_import_cycle') return `[eager_import_cycle] mutually dependent files: ${violation.files.join(', ')}`
  if (violation.kind === 'static_type_import_cycle') {
    return [
      `[static_type_import_cycle] cycle includes type-only dependencies: ${violation.files.join(', ')}`,
      ...violation.witness.map(edge =>
        `    [${edge.type}] ${edge.source}:${edge.line} -> ${edge.target} (${edge.specifier})`),
    ].join('\n')
  }
  if (violation.kind === 'scrollbar_property') {
    return `[scrollbar_property] ${violation.source}:${violation.line}:${violation.column} declares ${violation.property}. Use the shared custom-scrollbar styles.`
  }
  if (violation.kind === 'module_cycle') {
    return [
      `[module_cycle] ${violation.cycle.join(' -> ')} (SCC: ${violation.modules.join(', ')})`,
      ...violation.witness.map((edge) =>
        `    [${edge.type}] ${edge.source}:${edge.line} -> ${edge.target} (${edge.specifier})`),
    ].join('\n')
  }
  return `[${violation.kind}] ${violation.source} -> ${violation.target}${violation.cycle
    ? `\n    ${violation.cycle.join(' -> ')}` : ''}`
}

function runCli(root) {
  if (process.argv.includes('--graph')) {
    const graph = scanDependencies(root)
    const files = graph.files.map(file => ({ file, module: moduleInfo(file)?.name ?? null }))
    process.stdout.write(`${JSON.stringify({ files, edges: graph.edges }, null, 2)}\n`)
    return
  }

  const violations = newViolations(root)
  if (process.argv.includes('--list')) {
    process.stdout.write(`${JSON.stringify(violations, null, 2)}\n`)
    return
  }

  if (violations.length > 0) {
    console.error('Architecture boundary violations:')
    for (const violation of violations) console.error(`  ${formatViolation(violation)}`)
    process.exitCode = 1
    return
  }

  console.log(`Architecture boundaries passed (${DEFAULT_CONFIG.existingViolations.length} temporary exceptions, no new violations).`)
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  runCli(path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..'))
}
