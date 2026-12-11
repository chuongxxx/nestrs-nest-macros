//! Monomorphize generated descriptors for decorated generic methods. Rust
//! cannot reflect an open generic method at runtime; explicit #[instantiate]
//! selects concrete type/const arguments without rewriting the original method.
use crate::parser::{
    Attribute, ParseResult, Tokens, attr_one, code, split, split_enhancers, stream, tokens,
};
use quote::ToTokens;
use std::collections::BTreeMap;
use syn::{
    Expr, GenericArgument, GenericParam, Generics, Type,
    fold::{self, Fold},
};

pub(crate) struct Specialization {
    pub call_suffix: String,
    types: BTreeMap<String, Type>,
    constants: BTreeMap<String, Expr>,
    unique_traits: BTreeMap<String, syn::Path>,
    associated_traits: BTreeMap<(String, String), syn::Path>,
}
impl Specialization {
    pub fn from_generics(generics: &Generics, attrs: &[Attribute]) -> ParseResult<Self> {
        let selection = attr_one(attrs, "instantiate")?;
        let mut result = Self {
            call_suffix: String::new(),
            types: BTreeMap::new(),
            constants: BTreeMap::new(),
            unique_traits: BTreeMap::new(),
            associated_traits: BTreeMap::new(),
        };
        if generics.params.is_empty() {
            if selection.is_some() {
                return Err("Instantiate requires a generic method".into());
            }
            return Ok(result);
        }
        // Late-bound method lifetimes are inferred. DI/HTTP argument descriptors
        // remain owned/static; their Rust type bounds still apply.
        let parameters = generics
            .params
            .iter()
            .filter(|p| !matches!(p, GenericParam::Lifetime(_)))
            .collect::<Vec<_>>();
        // Parse each argument with the declared parameter kind. A token-count
        // heuristic cannot distinguish '<' in a const comparison from generic
        // angle brackets, and mis-splits const expressions containing commas.
        use syn::parse::{ParseStream, Parser};
        let mut calls = Vec::new();
        let arguments = selection.map(|a| stream(&a.args)).unwrap_or_default();
        let parse_arguments = |input: ParseStream<'_>| -> syn::Result<()> {
            for (index, parameter) in parameters.iter().enumerate() {
                if index != 0 {
                    input.parse::<syn::Token![,]>()?;
                }
                match parameter {
                    GenericParam::Type(parameter) => {
                        let ty: Type = input.parse()?;
                        calls.push(ty.to_token_stream().to_string());
                        result.types.insert(parameter.ident.to_string(), ty);
                    }
                    GenericParam::Const(parameter) => {
                        let expr: Expr = input.parse()?;
                        calls.push(format!("{{ {} }}", expr.to_token_stream()));
                        result.constants.insert(parameter.ident.to_string(), expr);
                    }
                    GenericParam::Lifetime(_) => unreachable!(),
                }
            }
            if !input.is_empty() && input.peek(syn::Token![,]) {
                input.parse::<syn::Token![,]>()?;
            }
            if !input.is_empty() {
                return Err(input.error("unexpected extra Instantiate argument"));
            }
            Ok(())
        };
        parse_arguments.parse(arguments).map_err(|e| format!("generic decorated method needs #[instantiate(...)] with {} type/const arguments: {e}", parameters.len()))?;
        // Rust's Concrete::Assoc is ambiguous after substitution; use the
        // declared trait when there is exactly one unambiguous positive bound.
        let mut traits: BTreeMap<String, Vec<syn::Path>> = BTreeMap::new();
        let mut record = |name: String,
                          bounds: &syn::punctuated::Punctuated<
            syn::TypeParamBound,
            syn::Token![+],
        >| {
            let paths = traits.entry(name).or_default();
            for bound in bounds {
                if let syn::TypeParamBound::Trait(trait_bound) = bound {
                    if !matches!(trait_bound.modifier, syn::TraitBoundModifier::None)
                        || trait_bound.lifetimes.is_some()
                    {
                        continue;
                    }
                    if !paths.iter().any(|p| {
                        p.to_token_stream().to_string()
                            == trait_bound.path.to_token_stream().to_string()
                    }) {
                        paths.push(trait_bound.path.clone());
                    }
                }
            }
        };
        for parameter in &generics.params {
            if let GenericParam::Type(parameter) = parameter {
                record(parameter.ident.to_string(), &parameter.bounds);
            }
        }
        if let Some(clause) = &generics.where_clause {
            for predicate in &clause.predicates {
                if let syn::WherePredicate::Type(predicate) = predicate
                    && predicate.lifetimes.is_none()
                    && let Type::Path(path) = &predicate.bounded_ty
                    && path.qself.is_none()
                    && let Some(ident) = path.path.get_ident()
                {
                    record(ident.to_string(), &predicate.bounds);
                }
            }
        }
        for (name, paths) in traits {
            let unique_bound = paths.len() == 1;
            let mut candidates: BTreeMap<String, Vec<syn::Path>> = BTreeMap::new();
            for path in paths {
                let mut path = result.fold_path(path);
                let mut associated = Vec::new();
                for segment in &mut path.segments {
                    if let syn::PathArguments::AngleBracketed(args) = &mut segment.arguments {
                        for argument in &args.args {
                            match argument {
                                GenericArgument::AssocType(value) => {
                                    associated.push(value.ident.to_string())
                                }
                                GenericArgument::AssocConst(value) => {
                                    associated.push(value.ident.to_string())
                                }
                                GenericArgument::Constraint(value) => {
                                    associated.push(value.ident.to_string())
                                }
                                _ => {}
                            }
                        }
                        args.args = std::mem::take(&mut args.args)
                            .into_iter()
                            .filter(|arg| {
                                !matches!(
                                    arg,
                                    GenericArgument::AssocType(_)
                                        | GenericArgument::AssocConst(_)
                                        | GenericArgument::Constraint(_)
                                )
                            })
                            .collect();
                        if args.args.is_empty() {
                            segment.arguments = syn::PathArguments::None;
                        }
                    }
                }
                for assoc in associated {
                    candidates.entry(assoc).or_default().push(path.clone());
                }
                if unique_bound {
                    result.unique_traits.insert(name.clone(), path);
                }
            }
            // T: Trait<Item = X> + Send + Sync identifies the owner of Item
            // without guessing which of the other bounds provides it.
            for (assoc, mut paths) in candidates {
                if paths.len() == 1 {
                    result
                        .associated_traits
                        .insert((name.clone(), assoc), paths.pop().unwrap());
                }
            }
        }
        if !calls.is_empty() {
            result.call_suffix = format!("::<{}>", calls.join(","));
        }
        Ok(result)
    }
    fn trait_for(&self, parameter: &str, tail: &syn::Path) -> Option<&syn::Path> {
        let associated = tail.segments.first()?.ident.to_string();
        self.associated_traits
            .get(&(parameter.to_owned(), associated))
            .or_else(|| self.unique_traits.get(parameter))
    }
    pub fn qualify_trait_self(&mut self, path: &str) -> ParseResult<()> {
        let path =
            syn::parse_str::<syn::Path>(path).map_err(|e| format!("invalid trait path: {e}"))?;
        self.types.insert("Self".into(), syn::parse_quote!(Self));
        self.unique_traits.insert("Self".into(), path);
        Ok(())
    }
    pub fn argument_type(&mut self, ty: &[proc_macro::TokenTree]) -> ParseResult<Tokens> {
        if self.types.is_empty() && self.constants.is_empty() {
            return Ok(ty.to_vec());
        }
        let ty: Type = syn::parse(stream(ty))
            .map_err(|e| format!("invalid generic parameter type {}: {e}", code(ty)))?;
        let folded = self.fold_type(ty);
        Ok(tokens(folded.into_token_stream().into()))
    }
    /// Fold only descriptor positions that are Rust expressions or explicit Di(Type).
    /// Keep original attributes on the method for diagnostics and normal cfg handling.
    pub fn descriptor_attributes(&mut self, attrs: &mut [Attribute]) -> ParseResult<()> {
        if self.types.is_empty() && self.constants.is_empty() {
            return Ok(());
        }
        for attr in attrs {
            if attr.name == "inject"
                && attr.args.len() >= 3
                && crate::parser::ident(&attr.args[0], "token")
                && crate::parser::punct(&attr.args[1], '=')
            {
                let expression: Expr = syn::parse(stream(&attr.args[2..]))
                    .map_err(|e| format!("invalid specialized Inject token expression: {e}"))?;
                let folded = self.fold_expr(expression);
                attr.args.truncate(2);
                attr.args.extend(tokens(folded.into_token_stream().into()));
                continue;
            }
            let enhancer = matches!(
                attr.name.as_str(),
                "use_guards" | "use_pipes" | "use_interceptors" | "use_filters"
            );
            let first_expr = match attr.name.as_str() {
                "header" | "redirect" => 1,
                "set_metadata" | "custom" | "http_code" | "use_guards" | "use_pipes"
                | "use_interceptors" | "use_filters" => 0,
                _ => continue,
            };
            let mut parts = if enhancer {
                split_enhancers(&attr.args)?
            } else {
                split(&attr.args)
            };
            for (index, part) in parts.iter_mut().enumerate() {
                if index < first_expr || (attr.name == "custom" && index != 0) {
                    continue;
                }
                if matches!(
                    attr.name.as_str(),
                    "use_guards" | "use_pipes" | "use_interceptors" | "use_filters"
                ) && let [
                    proc_macro::TokenTree::Ident(name),
                    proc_macro::TokenTree::Group(group),
                ] = part.as_slice()
                    && matches!(name.to_string().as_str(), "Di" | "di")
                    && group.delimiter() == proc_macro::Delimiter::Parenthesis
                {
                    let ty: Type =
                        syn::parse(group.stream()).map_err(|e| format!("invalid Di type: {e}"))?;
                    let ty = self.fold_type(ty);
                    let inner = proc_macro::Group::new(
                        proc_macro::Delimiter::Parenthesis,
                        ty.into_token_stream().into(),
                    );
                    *part = vec![
                        proc_macro::TokenTree::Ident(name.clone()),
                        proc_macro::TokenTree::Group(inner),
                    ];
                } else {
                    let expression: Expr = syn::parse(stream(part))
                        .map_err(|e| format!("invalid {} descriptor expression: {e}", attr.name))?;
                    *part = tokens(self.fold_expr(expression).into_token_stream().into());
                }
            }
            let joined = parts.iter().map(|p| code(p)).collect::<Vec<_>>().join(",");
            attr.args = tokens(
                joined
                    .parse()
                    .map_err(|_| "invalid specialized descriptor")?,
            );
        }
        Ok(())
    }
}
impl Fold for Specialization {
    fn fold_type(&mut self, ty: Type) -> Type {
        if let Type::Path(path) = &ty
            && path.qself.is_none()
            && path.path.leading_colon.is_none()
            && let Some(first) = path.path.segments.first()
            && matches!(first.arguments, syn::PathArguments::None)
            && let Some(replacement) = self.types.get(&first.ident.to_string()).cloned()
        {
            if path.path.segments.len() == 1 {
                return replacement;
            }
            let mut tail = path.path.clone();
            tail.segments = tail.segments.into_iter().skip(1).collect();
            let tail = self.fold_path(tail);
            // Associated type shorthand is expressed as <Concrete>::Assoc;
            // qualified <T as Trait>::Assoc is handled by the default fold.
            if let Some(bound) = self.trait_for(&first.ident.to_string(), &tail) {
                return syn::parse_quote!(<#replacement as #bound>::#tail);
            }
            return syn::parse_quote!(<#replacement>::#tail);
        }
        fold::fold_type(self, ty)
    }
    fn fold_expr(&mut self, expr: Expr) -> Expr {
        if let Expr::Path(path) = &expr
            && path.qself.is_none()
            && let Some(ident) = path.path.get_ident()
            && let Some(replacement) = self.constants.get(&ident.to_string())
        {
            return replacement.clone();
        }
        if let Expr::Path(path) = &expr
            && path.qself.is_none()
            && path.path.leading_colon.is_none()
            && path.path.segments.len() > 1
            && let Some(first) = path.path.segments.first()
            && matches!(first.arguments, syn::PathArguments::None)
            && let Some(replacement) = self.types.get(&first.ident.to_string()).cloned()
        {
            let mut tail = path.path.clone();
            tail.segments = tail.segments.into_iter().skip(1).collect();
            let tail = self.fold_path(tail);
            if let Some(bound) = self.trait_for(&first.ident.to_string(), &tail) {
                return syn::parse_quote!(<#replacement as #bound>::#tail);
            }
            return syn::parse_quote!(<#replacement>::#tail);
        }
        fold::fold_expr(self, expr)
    }
    fn fold_generic_argument(&mut self, argument: GenericArgument) -> GenericArgument {
        // syn parses an unbraced const identifier as a type in ambiguous generic
        // argument syntax, e.g. Buffer<T, N>. The declared parameter kind tells
        // us how to substitute it without confusing a type and a constant.
        if let GenericArgument::Type(Type::Path(path)) = &argument
            && path.qself.is_none()
            && let Some(ident) = path.path.get_ident()
            && let Some(replacement) = self.constants.get(&ident.to_string())
        {
            let expr = replacement.clone();
            return GenericArgument::Const(syn::parse_quote!({ #expr }));
        }
        fold::fold_generic_argument(self, argument)
    }
}
