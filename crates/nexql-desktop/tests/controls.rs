//! Every element that reacts to a click has a role and a name, so that a
//! screen reader can say what it is and a keyboard can reach it. GPUI leaves
//! out an element without them without a word, and nothing else would notice.

use std::path::{Path, PathBuf};

use syn::spanned::Spanned as _;
use syn::visit::Visit;

/// Ways to give an element both, or to say that the keyboard has another way.
const NAMES: [&str; 3] = ["control", "row", "mouse_only"];
/// Functions of the kit that return elements that have them already. Helpers
/// of the app that do are found by what they return.
const KIT: [&str; 7] = [
    "button",
    "icon_label_button",
    "icon_button",
    "icon_button_sized",
    "action",
    "switch",
    "segment",
];
/// Closes a dialog when the space around it is clicked. Not a control: `Escape`
/// does the same, and a screen reader has no use for it.
const BACKDROPS: [&str; 2] = ["modal_backdrop", "dialog_backdrop"];
/// The toolkit's own controls name themselves by their label or tooltip.
const TOOLKIT: [&str; 2] = ["Button", "PopupMenuItem"];

struct Clicks<'a> {
    file: &'a Path,
    /// Helpers of the app, then variables of the function being read that hold
    /// a named element or a closure that makes one.
    named: Vec<String>,
    missing: Vec<String>,
    without_label: Vec<String>,
}

/// Whether something along `a.b().c()` names the element, or it began as one
/// that has a name.
fn has_name(mut on: &syn::Expr, named: &[String]) -> bool {
    loop {
        match on {
            syn::Expr::MethodCall(call) => {
                let method = call.method.to_string();
                if NAMES.contains(&method.as_str()) || is_named(&method, named) {
                    return true;
                }
                on = &call.receiver;
            }
            syn::Expr::Call(call) => {
                let syn::Expr::Path(path) = &*call.func else {
                    return false;
                };
                // A function that takes a named element and gives it back.
                if call.args.iter().any(|arg| has_name(arg, named)) {
                    return true;
                }
                let parts: Vec<String> = path
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                return parts
                    .iter()
                    .any(|p| TOOLKIT.contains(&p.as_str()) || is_named(p, named));
            }
            syn::Expr::Paren(inner) => on = &inner.expr,
            // A variable, or the element a `.when(.., |el| ..)` is called on.
            syn::Expr::Path(path) => {
                return path.path.get_ident().is_some_and(|name| {
                    let name = name.to_string();
                    named.contains(&name)
                });
            }
            _ => return false,
        }
    }
}

fn ident(pat: &syn::Pat) -> Option<String> {
    match pat {
        syn::Pat::Ident(name) => Some(name.ident.to_string()),
        syn::Pat::Type(typed) => ident(&typed.pat),
        _ => None,
    }
}

/// A click that is kept from what is underneath and does nothing else.
fn only_stops(call: &syn::ExprMethodCall) -> bool {
    let Some(syn::Expr::Closure(closure)) = call.args.first() else {
        return false;
    };
    let body = match &*closure.body {
        syn::Expr::Block(block) => match block.block.stmts.as_slice() {
            [syn::Stmt::Expr(only, _)] => only,
            _ => return false,
        },
        only => only,
    };
    matches!(body, syn::Expr::MethodCall(stop) if stop.method == "stop_propagation")
}

fn is_named(function: &str, named: &[String]) -> bool {
    KIT.contains(&function) || BACKDROPS.contains(&function) || named.iter().any(|n| n == function)
}

impl<'ast> Visit<'ast> for Clicks<'_> {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "on_click" && !only_stops(call) && !has_name(&call.receiver, &self.named)
        {
            self.missing.push(at(self.file, call.method.span()));
        }
        self.visit_expr(&call.receiver);
        let named = has_name(&call.receiver, &self.named);
        for arg in &call.args {
            let before = self.named.len();
            if named && let syn::Expr::Closure(closure) = arg {
                self.named.extend(closure.inputs.first().and_then(ident));
            }
            self.visit_expr(arg);
            self.named.truncate(before);
        }
    }

    /// Variables count from here to the end of the function.
    fn visit_local(&mut self, local: &'ast syn::Local) {
        syn::visit::visit_local(self, local);
        let Some(init) = &local.init else {
            return;
        };
        // What a closure returns is found by its body, anything else by the
        // element it starts with.
        let found = if let syn::Expr::Closure(closure) = &*init.expr {
            let mut names = Names {
                named: &self.named,
                found: false,
            };
            names.visit_expr(&closure.body);
            names.found
        } else {
            has_name(&init.expr, &self.named)
        };
        if found {
            match &local.pat {
                syn::Pat::Tuple(parts) => self.named.extend(parts.elems.iter().filter_map(ident)),
                one => self.named.extend(ident(one)),
            }
        }
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let before = self.named.len();
        syn::visit::visit_impl_item_fn(self, f);
        self.named.truncate(before);
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let before = self.named.len();
        syn::visit::visit_item_fn(self, f);
        self.named.truncate(before);
    }

    /// Text fields: `Input::new(..)` has to be followed by `.aria_label(..)`.
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if let syn::Expr::MethodCall(_) | syn::Expr::Call(_) = expr {
            let (mut on, mut label) = (expr, false);
            while let syn::Expr::MethodCall(call) = on {
                label |= call.method == "aria_label" || call.method == "accessibility_label";
                on = &call.receiver;
            }
            if let syn::Expr::Call(call) = on
                && let syn::Expr::Path(path) = &*call.func
                && path.path.segments.len() == 2
                && ["Input", "Editor", "Textarea", "DataTable"]
                    .contains(&path.path.segments[0].ident.to_string().as_str())
                && path.path.segments[1].ident == "new"
            {
                if !label {
                    self.without_label.push(at(self.file, call.span()));
                }
                // The parts of this chain are not chains of their own.
                let mut on = expr;
                while let syn::Expr::MethodCall(call) = on {
                    call.args.iter().for_each(|arg| self.visit_expr(arg));
                    on = &call.receiver;
                }
                return;
            }
        }
        syn::visit::visit_expr(self, expr);
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let test = item.attrs.iter().any(|a| {
            a.path().is_ident("cfg")
                && a.meta
                    .require_list()
                    .is_ok_and(|list| list.tokens.to_string() == "test")
        });
        if !test {
            syn::visit::visit_item_mod(self, item);
        }
    }
}

fn at(file: &Path, span: proc_macro2::Span) -> String {
    format!("{}:{}", file.display(), span.start().line)
}

/// Functions of the app that return an element they named, so that it can be
/// clicked where they are used: `toggle_chip(..).on_click(..)`.
struct Helpers {
    known: Vec<String>,
}

/// Whether anything in a body names an element.
struct Names<'a> {
    named: &'a [String],
    found: bool,
}

impl<'ast> Visit<'ast> for Names<'_> {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        self.found |= NAMES.contains(&method.as_str()) || is_named(&method, self.named);
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        self.found |= path
            .path
            .get_ident()
            .is_some_and(|name| self.named.contains(&name.to_string()));
    }
}

impl<'ast> Visit<'ast> for Helpers {
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        self.look_at(&f.sig, &f.block);
        syn::visit::visit_impl_item_fn(self, f);
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.look_at(&f.sig, &f.block);
        syn::visit::visit_item_fn(self, f);
    }
}

impl Helpers {
    fn look_at(&mut self, sig: &syn::Signature, block: &syn::Block) {
        let name = sig.ident.to_string();
        let syn::ReturnType::Type(_, returned) = &sig.output else {
            return;
        };
        // `Stateful<Div>`, or a tuple that starts with one.
        let mut returned = &**returned;
        if let syn::Type::Tuple(parts) = returned
            && let Some(first) = parts.elems.first()
        {
            returned = first;
        }
        let element = matches!(returned, syn::Type::Path(path)
            if path.path.segments.last().is_some_and(|s| s.ident == "Stateful" || s.ident == "Chip"));
        if !element || self.known.contains(&name) {
            return;
        }
        let mut names = Names {
            named: &self.known,
            found: false,
        };
        names.visit_block(block);
        if names.found {
            self.known.push(name);
        }
    }
}

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                sources(&path, found);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" {
            found.push(path);
        }
    }
}

#[test]
fn every_control_has_a_role_and_a_name() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let parsed: Vec<(PathBuf, syn::File)> = files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            let file = syn::parse_file(&text).unwrap();
            (path.strip_prefix(&src).unwrap().to_path_buf(), file)
        })
        .collect();
    assert!(parsed.len() > 100, "the sources were found");

    let mut helpers = Helpers { known: Vec::new() };
    loop {
        let before = helpers.known.len();
        parsed.iter().for_each(|(_, f)| helpers.visit_file(f));
        if helpers.known.len() == before {
            break;
        }
    }

    let (mut missing, mut without_label) = (Vec::new(), Vec::new());
    for (path, file) in &parsed {
        let mut clicks = Clicks {
            file: path,
            named: helpers.known.clone(),
            missing: Vec::new(),
            without_label: Vec::new(),
        };
        clicks.visit_file(file);
        missing.extend(clicks.missing);
        without_label.extend(clicks.without_label);
    }
    assert!(
        missing.is_empty() && without_label.is_empty(),
        "{} clicks on elements without `.control(role, name)` or `.row(role, name)`:\n{}\n\n\
         {} fields without `.aria_label(..)`:\n{}",
        missing.len(),
        missing.join("\n"),
        without_label.len(),
        without_label.join("\n"),
    );
}
