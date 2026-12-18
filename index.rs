#![forbid(unsafe_code)]
#![allow(non_snake_case)] // Preserve NestJS decorator API names.
//! Native Rust attribute macros. Nested attributes are consumed by the outer
//! macro, so no unsupported runtime decorator or duplicate registry is needed.
use proc_macro::TokenStream;
mod conditional;
#[path = "controller.rs"]
mod controller_impl;
#[path = "decorators/idempotent.decorator.rs"]
mod idempotent_decorator;
#[path = "module.rs"]
mod module_impl;
#[path="decorators/message-pattern.decorator.rs"]
mod message_pattern;
#[path = "parser.rs"]
mod parser;
#[path = "provider.rs"]
mod provider;
mod specialization;
#[path="decorators/socket-gateway.decorator.rs"]
mod socket_gateway;
#[proc_macro_attribute]
pub fn WebSocketGateway(args:TokenStream,input:TokenStream)->TokenStream{
    expand(conditional::expand(args,input,socket_gateway::expand))
}

fn expand(result: Result<TokenStream, String>) -> TokenStream {
    result.unwrap_or_else(|message| {
        format!("compile_error!({message:?});")
            .parse()
            .expect("diagnostic")
    })
}
#[proc_macro_attribute]
pub fn Injectable(args: TokenStream, input: TokenStream) -> TokenStream {
    expand(conditional::expand(args, input, |args, input| {
        provider::expand(args, input, false)
    }))
}
#[proc_macro_attribute]
pub fn Controller(args: TokenStream, input: TokenStream) -> TokenStream {
    expand(conditional::expand(args, input, |args, input| {
        message_pattern::expand(args,input)
    }))
}
#[proc_macro_attribute]
pub fn Module(args: TokenStream, input: TokenStream) -> TokenStream {
    expand(conditional::expand(args, input, module_impl::expand))
}

/// Apply GraphQL idempotency to marked resolvers inside an async-graphql object.
#[proc_macro_attribute]
pub fn Idempotent(args: TokenStream, input: TokenStream) -> TokenStream {
    idempotent_decorator::expand(args, input)
}

/// Compatibility spelling; use `#[Injectable]` in new code.
#[proc_macro_attribute]
pub fn injectable(args: TokenStream, input: TokenStream) -> TokenStream {
    Injectable(args, input)
}

/// Compatibility spelling; use `#[Controller]` in new code.
#[proc_macro_attribute]
pub fn controller(args: TokenStream, input: TokenStream) -> TokenStream {
    Controller(args, input)
}

/// Compatibility spelling; use `#[Module]` in new code.
#[proc_macro_attribute]
pub fn module(args: TokenStream, input: TokenStream) -> TokenStream {
    Module(args, input)
}

#[proc_macro_attribute]
pub fn Global(args: TokenStream, input: TokenStream) -> TokenStream {
    expand(conditional::expand(args, input, |args, input| {
        use parser::*;
        if !args.is_empty() {
            return Err("Global does not take arguments".into());
        }
        let t = tokens(input);
        let (attrs, n) = attributes(&t)?;
        let a = attr_one(&attrs, "module")?.ok_or("Global requires Module")?;
        let mut rest = tokens("#[Global]".parse().expect("static marker"));
        rest.extend(
            attrs
                .iter()
                .filter(|a| a.name != "module")
                .flat_map(|a| a.original.clone()),
        );
        rest.extend(t[n..].iter().cloned());
        module_impl::expand(stream(&a.args), stream(&rest))
    }))
}
#[proc_macro_attribute]
pub fn global(args: TokenStream, input: TokenStream) -> TokenStream {
    Global(args, input)
}

/// Native filter selection by HTTP status and/or Rust exception type.
/// Empty arguments catch all. A typed cause is attached by HttpError::withCause.
#[proc_macro_attribute]
pub fn Catch(args: TokenStream, input: TokenStream) -> TokenStream {
    expand(conditional::expand(args, input, |args, input| {
        use syn::parse::{ParseStream, Parser};
        let parse = |input: ParseStream<'_>| -> syn::Result<(Vec<u16>, Vec<syn::Type>)> {
            let mut statuses = Vec::new();
            let mut types = Vec::new();
            while !input.is_empty() {
                if input.peek(syn::LitInt) {
                    let value: syn::LitInt = input.parse()?;
                    let status = value.base10_parse::<u16>()?;
                    if !(400..=599).contains(&status) {
                        return Err(syn::Error::new(
                            value.span(),
                            "Catch status must be 400..599",
                        ));
                    }
                    if !statuses.contains(&status) {
                        statuses.push(status);
                    }
                } else {
                    types.push(input.parse::<syn::Type>()?);
                }
                if input.is_empty() {
                    break;
                }
                input.parse::<syn::Token![,]>()?;
            }
            Ok((statuses, types))
        };
        let (statuses, types) = parse
            .parse(args)
            .map_err(|e| format!("invalid Catch selector: {e}"))?;
        let mut item: syn::ItemImpl = syn::parse(input).map_err(|e| format!("Catch requires an ExceptionFilterClass or ExternalExceptionFilterClass trait impl: {e}"))?;
        let valid = item.trait_.as_ref().is_some_and(|(negative, path, _)| {
            negative.is_none()
                && path.segments.last().is_some_and(|s| {
                    s.ident == "ExceptionFilterClass" || s.ident == "ExternalExceptionFilterClass"
                })
        });
        if !valid {
            return Err(
                "Catch requires an ExceptionFilterClass or ExternalExceptionFilterClass trait impl"
                    .into(),
            );
        }
        if item.items.iter().any(|member| matches!(member, syn::ImplItem::Fn(method) if method.sig.ident == "statuses" || method.sig.ident == "exceptionTypes")) {
            return Err("Catch cannot also define statuses() or exceptionTypes() explicitly".into());
        }
        item.items.push(syn::parse_quote!(
            fn statuses() -> ::std::vec::Vec<u16> {
                ::std::vec![#(#statuses),*]
            }
        ));
        item.items.push(syn::parse_quote!(
            fn exceptionTypes() -> ::std::vec::Vec<::std::any::TypeId> {
                ::std::vec![#(::std::any::TypeId::of::<#types>()),*]
            }
        ));
        Ok(quote::quote!(#item).into())
    }))
}

/// Bind class middleware through Core's request-aware DI in NestModule::configure.
#[proc_macro_attribute]
pub fn Configure(args: TokenStream, input: TokenStream) -> TokenStream {
    syn::parse_macro_input!(args as syn::parse::Nothing);
    let method = syn::parse_macro_input!(input as syn::ImplItemFn);
    configure::expand(method)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

mod configure;
