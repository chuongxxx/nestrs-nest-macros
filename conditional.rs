//! Conditional decorators are resolved by rustc, not by inspecting the host's
//! environment (which would be incorrect for cross-compilation). Emit mutually
//! exclusive expansions. Each disabled branch also disables its generated
//! registrations, dependencies, routes, lifecycle hooks, and diagnostics.
use crate::parser::ParseResult;
use proc_macro::TokenStream;
use quote::{ToTokens, quote};
use std::collections::{BTreeMap, VecDeque};
use syn::{Attribute, ImplItem, Item, Meta, Token, punctuated::Punctuated};

const MAX_PREDICATES: usize = 8;
type Decisions = BTreeMap<String, (Meta, bool)>;
enum DecisionError {
    Need(Box<Meta>),
    Invalid(String),
}

fn decide(meta: Meta, decisions: &Decisions) -> Result<bool, DecisionError> {
    // Decompose the standard boolean cfg predicates. The same feature in
    // `cfg(feature = "x")`, `not(feature = "x")`, and `all(...)` is one
    // decision rather than three unrelated predicates and impossible branches.
    if let Meta::List(list) = &meta
        && (list.path.is_ident("all") || list.path.is_ident("any") || list.path.is_ident("not"))
    {
        let children = list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .map_err(|e| DecisionError::Invalid(e.to_string()))?;
        if list.path.is_ident("not") {
            if children.len() != 1 {
                return Err(DecisionError::Invalid(
                    "cfg(not(...)) requires one predicate".into(),
                ));
            }
            return decide(
                children.into_iter().next().expect("one predicate"),
                decisions,
            )
            .map(|value| !value);
        }
        let all = list.path.is_ident("all");
        let mut need = None;
        for child in children {
            match decide(child, decisions) {
                Ok(value) if value != all => return Ok(!all),
                Ok(_) => {}
                Err(DecisionError::Need(predicate)) => {
                    if need.is_none() {
                        need = Some(predicate);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        return need.map_or(Ok(all), |predicate| Err(DecisionError::Need(predicate)));
    }
    let key = meta.to_token_stream().to_string();
    decisions
        .get(&key)
        .map(|(_, value)| *value)
        .ok_or_else(|| DecisionError::Need(Box::new(meta)))
}
fn normalize(attrs: &mut Vec<Attribute>, decisions: &Decisions) -> Result<bool, DecisionError> {
    let mut queue = VecDeque::from(std::mem::take(attrs));
    while let Some(attr) = queue.pop_front() {
        if attr.path().is_ident("cfg") {
            let meta = attr
                .parse_args::<Meta>()
                .map_err(|e| DecisionError::Invalid(e.to_string()))?;
            if !decide(meta, decisions)? {
                return Ok(false);
            }
        } else if attr.path().is_ident("cfg_attr") {
            let nested = attr
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .map_err(|e| DecisionError::Invalid(e.to_string()))?;
            let mut parts = nested.into_iter();
            let pred = parts
                .next()
                .ok_or_else(|| DecisionError::Invalid("cfg_attr requires a predicate".into()))?;
            if decide(pred, decisions)? {
                // Preserve original ordering, including nested cfg_attr.
                for meta in parts.collect::<Vec<_>>().into_iter().rev() {
                    queue.push_front(syn::parse_quote!(#[#meta]));
                }
            }
        } else {
            attrs.push(attr);
        }
    }
    Ok(true)
}
fn normalize_generics(
    generics: &mut syn::Generics,
    decisions: &Decisions,
) -> Result<(), DecisionError> {
    let mut kept = Punctuated::new();
    for mut parameter in std::mem::take(&mut generics.params) {
        let attrs = match &mut parameter {
            syn::GenericParam::Lifetime(value) => &mut value.attrs,
            syn::GenericParam::Type(value) => &mut value.attrs,
            syn::GenericParam::Const(value) => &mut value.attrs,
        };
        if normalize(attrs, decisions)? {
            kept.push(parameter);
        }
    }
    generics.params = kept;
    if generics.params.is_empty() {
        generics.lt_token = None;
        generics.gt_token = None;
    }
    Ok(())
}
fn normalize_fields(fields: &mut syn::Fields, decisions: &Decisions) -> Result<(), DecisionError> {
    let entries = match fields {
        syn::Fields::Named(fields) => &mut fields.named,
        syn::Fields::Unnamed(fields) => &mut fields.unnamed,
        syn::Fields::Unit => return Ok(()),
    };
    let mut kept = Punctuated::new();
    for mut field in std::mem::take(entries) {
        if normalize(&mut field.attrs, decisions)? {
            kept.push(field);
        }
    }
    *entries = kept;
    Ok(())
}
fn normalize_item(item: &mut Item, decisions: &Decisions) -> Result<bool, DecisionError> {
    match item {
        Item::Struct(item) => {
            if !normalize(&mut item.attrs, decisions)? {
                return Ok(false);
            }
            normalize_generics(&mut item.generics, decisions)?;
            normalize_fields(&mut item.fields, decisions)?;
            Ok(true)
        }
        Item::Impl(item) => {
            if !normalize(&mut item.attrs, decisions)? {
                return Ok(false);
            }
            normalize_generics(&mut item.generics, decisions)?;
            let mut kept = Vec::new();
            for mut member in std::mem::take(&mut item.items) {
                let attrs = match &mut member {
                    ImplItem::Fn(value) => &mut value.attrs,
                    ImplItem::Const(value) => &mut value.attrs,
                    ImplItem::Type(value) => &mut value.attrs,
                    ImplItem::Macro(value) => &mut value.attrs,
                    _ => {
                        kept.push(member);
                        continue;
                    }
                };
                if !normalize(attrs, decisions)? {
                    continue;
                }
                if let ImplItem::Fn(method) = &mut member {
                    normalize_generics(&mut method.sig.generics, decisions)?;
                    let mut inputs = Punctuated::new();
                    for mut input in std::mem::take(&mut method.sig.inputs) {
                        let attrs = match &mut input {
                            syn::FnArg::Receiver(arg) => &mut arg.attrs,
                            syn::FnArg::Typed(arg) => &mut arg.attrs,
                        };
                        if normalize(attrs, decisions)? {
                            inputs.push(input);
                        }
                    }
                    method.sig.inputs = inputs;
                }
                kept.push(member);
            }
            item.items = kept;
            Ok(true)
        }
        _ => Err(DecisionError::Invalid(
            "Nest registration requires a struct or impl".into(),
        )),
    }
}

pub(crate) fn expand(
    args: TokenStream,
    input: TokenStream,
    mut generate: impl FnMut(TokenStream, TokenStream) -> ParseResult<TokenStream>,
) -> ParseResult<TokenStream> {
    // Preserve the original token stream on the normal path. syn is used only
    // for conditional normalization, not for changing ordinary source spans.
    if !input.to_string().contains("cfg") {
        return generate(args, input);
    }
    let original: Item = syn::parse(input.clone()).map_err(|e| e.to_string())?;
    let mut initial = original.clone();
    if matches!(normalize_item(&mut initial, &Decisions::new()), Ok(true)) {
        return generate(args, initial.into_token_stream().into());
    }
    let mut work = vec![Decisions::new()];
    let mut result = TokenStream::new();
    while let Some(decisions) = work.pop() {
        let mut item = original.clone();
        let normalized = normalize_item(&mut item, &decisions);
        if let Err(DecisionError::Need(predicate)) = &normalized {
            if decisions.len() >= MAX_PREDICATES {
                return Err("too many independent cfg predicates in one Nest registration; split the implementation into a concrete module boundary".into());
            }
            let key = predicate.to_token_stream().to_string();
            for value in [false, true] {
                let mut next = decisions.clone();
                next.insert(key.clone(), (predicate.as_ref().clone(), value));
                work.push(next);
            }
            continue;
        }
        let conditions = decisions
            .values()
            .map(|(predicate, value)| {
                if *value {
                    quote!(#predicate)
                } else {
                    quote!(not(#predicate))
                }
            })
            .collect::<Vec<_>>();
        let guard = quote!(#[cfg(all(#(#conditions),*))]);
        let generated = match normalized {
            Ok(false) => continue,
            Ok(true) => generate(args.clone(), item.into_token_stream().into()),
            Err(DecisionError::Invalid(error)) => Err(error),
            Err(DecisionError::Need(_)) => unreachable!(),
        };
        // A diagnostic in a disabled branch must not fail the active build.
        match generated
            .and_then(|expanded| syn::parse::<syn::File>(expanded).map_err(|e| e.to_string()))
        {
            Ok(file) => {
                for item in file.items {
                    result.extend(TokenStream::from(quote!(#guard #item)));
                }
            }
            Err(message) => {
                result.extend(TokenStream::from(quote!(#guard compile_error!(#message);)))
            }
        }
    }
    Ok(result)
}
