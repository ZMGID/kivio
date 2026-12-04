use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Item, Lit, Meta, Token, UseTree};

type Adjacency = BTreeMap<String, BTreeSet<String>>;

#[derive(Serialize)]
struct Graph {
    modules: BTreeSet<String>,
    files: BTreeSet<String>,
    edges: Vec<Edge>,
    strongly_connected: Vec<Vec<String>>,
    strongly_connected_without_test_only_references: Vec<Vec<String>>,
}

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq, Serialize)]
struct Edge {
    from: String,
    to: String,
    file: String,
    line: usize,
    path: String,
    test_only: bool,
}

#[derive(Default)]
struct Scanner {
    root: PathBuf,
    modules: BTreeSet<String>,
    files: BTreeSet<String>,
    edges: BTreeSet<Edge>,
    errors: Vec<String>,
}

struct Module<'a> {
    scanner: &'a mut Scanner,
    file: String,
    default_dir: PathBuf,
    attribute_dir: PathBuf,
    module: Vec<String>,
    test_only: bool,
}

fn test_only(attrs: &[Attribute]) -> bool {
    fn requires_test(meta: &Meta) -> bool {
        match meta {
            Meta::Path(path) => path.is_ident("test"),
            Meta::List(list) if list.path.is_ident("all") || list.path.is_ident("any") => {
                let Ok(children) =
                    Punctuated::<Meta, Token![,]>::parse_terminated.parse2(list.tokens.clone())
                else {
                    return false;
                };
                if list.path.is_ident("all") {
                    children.iter().any(requires_test)
                } else {
                    !children.is_empty() && children.iter().all(requires_test)
                }
            }
            _ => false,
        }
    }
    attrs.iter().any(|attr| {
        let path = attr.path();
        let tokio_test = path.segments.len() == 2
            && path.segments[0].ident == "tokio"
            && path.segments[1].ident == "test";
        path.is_ident("test")
            || tokio_test
            || path.is_ident("cfg")
                && attr
                    .parse_args::<Meta>()
                    .ok()
                    .is_some_and(|meta| requires_test(&meta))
    })
}

fn path_attribute(attrs: &[Attribute]) -> Option<PathBuf> {
    attrs.iter().find_map(|attr| {
        let Meta::NameValue(value) = &attr.meta else {
            return None;
        };
        if !value.path.is_ident("path") {
            return None;
        }
        match &value.value {
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(path),
                ..
            }) => Some(path.value().into()),
            _ => None,
        }
    })
}

impl Scanner {
    fn scan_file(
        &mut self,
        file: &Path,
        module: Vec<String>,
        inherited_test_only: bool,
        explicit_path: bool,
    ) {
        let result = self.read_file(file, module, inherited_test_only, explicit_path);
        if let Err(error) = result {
            self.errors.push(error);
        }
    }

    fn read_file(
        &mut self,
        file: &Path,
        module: Vec<String>,
        inherited_test_only: bool,
        explicit_path: bool,
    ) -> Result<(), String> {
        let file = file
            .canonicalize()
            .map_err(|error| format!("{}: {error}", file.display()))?;
        let relative_file = file
            .strip_prefix(&self.root)
            .map_err(|_| format!("{} is outside the repository", file.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        let source =
            fs::read_to_string(&file).map_err(|error| format!("{relative_file}: {error}"))?;
        let ast = syn::parse_file(&source)
            .map_err(|error| format!("{relative_file}:{}: {error}", error.span().start().line))?;
        if module.is_empty() {
            self.modules
                .extend(ast.items.iter().filter_map(|item| match item {
                    Item::Mod(module) => Some(module.ident.to_string()),
                    _ => None,
                }));
        }
        self.files.insert(relative_file.clone());
        let directory = file.parent().expect("source directory").to_owned();
        let default_dir = if module.is_empty() || explicit_path || file.ends_with("mod.rs") {
            directory.clone()
        } else {
            file.with_extension("")
        };
        let mut visitor = Module {
            scanner: self,
            file: relative_file,
            default_dir,
            attribute_dir: directory,
            module,
            test_only: inherited_test_only || test_only(&ast.attrs),
        };
        visitor.visit_file(&ast);
        Ok(())
    }
}

impl Module<'_> {
    fn record(&mut self, segments: &[&syn::Ident]) {
        let [first, remaining @ ..] = segments else {
            return;
        };
        let target = if *first == "crate" || (*first == "self" && self.module.is_empty()) {
            remaining.first()
        } else if *first == "super" {
            let ascents = segments.iter().take_while(|&&part| part == "super").count();
            if ascents != self.module.len() {
                return;
            }
            segments.get(ascents)
        } else {
            None
        };
        let Some(target) = target else { return };
        let line = target.span().start().line;
        let target = target.to_string();
        let owner = self.module.first().map_or("<lib>", String::as_str);
        if owner == target || !self.scanner.modules.contains(&target) {
            return;
        }
        self.scanner.edges.insert(Edge {
            from: owner.to_owned(),
            to: target,
            file: self.file.clone(),
            line,
            path: segments
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("::"),
            test_only: self.test_only,
        });
    }

    fn with_test_scope(&mut self, attrs: &[Attribute], visit: impl FnOnce(&mut Self)) {
        let previous = self.test_only;
        self.test_only |= test_only(attrs);
        visit(self);
        self.test_only = previous;
    }

    fn record_use<'a>(&mut self, tree: &'a UseTree, prefix: &mut Vec<&'a syn::Ident>) {
        match tree {
            UseTree::Path(node) => {
                prefix.push(&node.ident);
                self.record_use(&node.tree, prefix);
                prefix.pop();
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.record_use(tree, prefix);
                }
            }
            UseTree::Name(name) => {
                prefix.push(&name.ident);
                self.record(prefix);
                prefix.pop();
            }
            UseTree::Rename(rename) => {
                prefix.push(&rename.ident);
                self.record(prefix);
                prefix.pop();
            }
            UseTree::Glob(_) => self.record(prefix),
        }
    }
}

impl<'ast> Visit<'ast> for Module<'_> {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.leading_colon.is_none() {
            self.record(
                &path
                    .segments
                    .iter()
                    .map(|segment| &segment.ident)
                    .collect::<Vec<_>>(),
            );
        }
        visit::visit_path(self, path);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let attrs: &[_] = match item {
            Item::Fn(item) => &item.attrs,
            Item::Impl(item) => &item.attrs,
            Item::Mod(item) => &item.attrs,
            Item::Use(item) => &item.attrs,
            _ => &[],
        };
        self.with_test_scope(attrs, |visitor| visit::visit_item(visitor, item));
    }

    fn visit_item_use(&mut self, usage: &'ast syn::ItemUse) {
        if usage.leading_colon.is_none() {
            self.record_use(&usage.tree, &mut Vec::new());
        }
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        self.with_test_scope(&method.attrs, |visitor| {
            visit::visit_impl_item_fn(visitor, method)
        });
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let name = item.ident.to_string();
        let mut module = self.module.clone();
        module.push(name.clone());
        let path = path_attribute(&item.attrs);
        if let Some((_, items)) = &item.content {
            let directory = path.map_or_else(
                || self.default_dir.join(&name),
                |path| self.attribute_dir.join(path),
            );
            let mut nested = Module {
                scanner: self.scanner,
                file: self.file.clone(),
                attribute_dir: directory.clone(),
                default_dir: directory,
                module,
                test_only: self.test_only,
            };
            for item in items {
                nested.visit_item(item);
            }
            return;
        }
        let explicit_path = path.is_some();
        let source = if let Some(path) = path {
            self.attribute_dir.join(path)
        } else {
            let standard = self.default_dir.join(format!("{name}.rs"));
            let legacy = self.default_dir.join(&name).join("mod.rs");
            match (standard.is_file(), legacy.is_file()) {
                (true, false) => standard,
                (false, true) => legacy,
                _ => {
                    self.scanner.errors.push(format!(
                        "{}:{}: expected one source for module {name} at {} or {}",
                        self.file,
                        item.span().start().line,
                        standard.display(),
                        legacy.display()
                    ));
                    return;
                }
            }
        };
        self.scanner
            .scan_file(&source, module, self.test_only, explicit_path);
    }
}

fn reachable<'a>(start: &'a str, edges: &'a Adjacency) -> BTreeSet<&'a str> {
    let mut result = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if result.insert(node) {
            if let Some(children) = edges.get(node) {
                stack.extend(children.iter().map(String::as_str));
            }
        }
    }
    result
}

fn strongly_connected(
    modules: &BTreeSet<String>,
    edges: &BTreeSet<Edge>,
    include_test_only: bool,
) -> Vec<Vec<String>> {
    let mut adjacency = Adjacency::new();
    for edge in edges {
        if include_test_only || !edge.test_only {
            adjacency
                .entry(edge.from.clone())
                .or_default()
                .insert(edge.to.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let mut groups = Vec::new();
    for node in modules {
        if seen.contains(node) {
            continue;
        }
        let group: Vec<_> = reachable(node, &adjacency)
            .into_iter()
            .filter(|other| reachable(other, &adjacency).contains(node.as_str()))
            .map(str::to_owned)
            .collect();
        seen.extend(group.iter().cloned());
        if group.len() > 1 {
            groups.push(group);
        }
    }
    groups
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .canonicalize()?;
    let entry = root.join("src-tauri/src/lib.rs");
    let mut scanner = Scanner {
        root,
        ..Scanner::default()
    };
    scanner.scan_file(&entry, Vec::new(), false, false);
    if !scanner.errors.is_empty() {
        return Err(scanner.errors.join("\n").into());
    }
    let graph = Graph {
        strongly_connected: strongly_connected(&scanner.modules, &scanner.edges, true),
        strongly_connected_without_test_only_references: strongly_connected(
            &scanner.modules,
            &scanner.edges,
            false,
        ),
        modules: scanner.modules,
        files: scanner.files,
        edges: scanner.edges.into_iter().collect(),
    };
    serde_json::to_writer_pretty(std::io::stdout().lock(), &graph)?;
    println!();
    Ok(())
}
