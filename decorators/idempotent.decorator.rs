use heck::ToLowerCamelCase;
use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Attribute, Expr, FnArg, ImplItem, ImplItemFn, ItemImpl, Lit, Meta, Pat, Type,
    punctuated::Punctuated, spanned::Spanned,
};

pub fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    let parsed = syn::parse::<ItemImpl>(input).and_then(|mut implementation| {
        let all = match args.to_string().as_str() {
            "" => false,
            "all" => true,
            _ => {
                return Err(syn::Error::new(
                    implementation.span(),
                    "expected Idempotent or Idempotent(all)",
                ));
            }
        };
        let owner = &implementation.self_ty;
        for item in &mut implementation.items {
            let ImplItem::Fn(method) = item else { continue };
            let marker = method
                .attrs
                .iter()
                .position(|attr| attr.path().is_ident("Idempotent"))
                .map(|index| method.attrs.remove(index));
            if marker.is_none() && (!all || method.sig.asyncness.is_none() || skipped(method)) {
                continue;
            }
            let mode = key_source(marker.as_ref())?;
            wrap(method, owner, mode, marker.is_some())?;
        }
        Ok(quote!(#implementation))
    });
    parsed
        .unwrap_or_else(|error| error.to_compile_error())
        .into()
}

fn skipped(method: &ImplItemFn) -> bool {
    method.attrs.iter().any(|attribute| {
        options(attribute)
            .iter()
            .any(|meta| meta.path().is_ident("skip"))
    })
}

fn options(attribute: &Attribute) -> Vec<Meta> {
    if !attribute.path().is_ident("graphql") {
        return Vec::new();
    }
    attribute
        .parse_args_with(Punctuated::<Meta, syn::Token![,]>::parse_terminated)
        .map(|items| items.into_iter().collect())
        .unwrap_or_default()
}

fn key_source(marker: Option<&Attribute>) -> syn::Result<proc_macro2::TokenStream> {
    let Some(marker) = marker.filter(|attribute| !matches!(attribute.meta, Meta::Path(_))) else {
        return Ok(quote!(::nest_idempotency::graphql::KeySource::Default));
    };
    let setting = marker.parse_args::<syn::MetaNameValue>()?;
    let Expr::Lit(value) = setting.value else {
        return Err(syn::Error::new(
            setting.span(),
            "expected a GraphQL argument path or header name",
        ));
    };
    let Lit::Str(value) = value.lit else {
        return Err(syn::Error::new(
            value.span(),
            "expected a quoted argument path or header name",
        ));
    };
    if setting.path.is_ident("arg") {
        return Ok(quote!(::nest_idempotency::graphql::KeySource::Argument(#value)));
    }
    if setting.path.is_ident("header") {
        return Ok(quote!(::nest_idempotency::graphql::KeySource::Header(#value)));
    }
    Err(syn::Error::new(
        setting.path.span(),
        "expected arg or header",
    ))
}

fn is_context(ty: &Type) -> bool {
    matches!(ty, Type::Reference(reference) if
        matches!(reference.elem.as_ref(), Type::Path(path) if
            path.path.segments.last().is_some_and(|segment| segment.ident == "Context")))
}

fn wrap(
    method: &mut ImplItemFn,
    owner: &Type,
    mode: proc_macro2::TokenStream,
    explicit: bool,
) -> syn::Result<()> {
    if method.sig.asyncness.is_none() || method.sig.receiver().is_none() {
        return Err(syn::Error::new(
            method.sig.span(),
            "Idempotent requires an async GraphQL resolver",
        ));
    }
    let mut context = None;
    let mut arguments = Vec::new();
    for input in &method.sig.inputs {
        let FnArg::Typed(input) = input else { continue };
        let Pat::Ident(parameter) = input.pat.as_ref() else {
            if is_context(&input.ty) {
                continue;
            }
            return Err(syn::Error::new(
                input.pat.span(),
                "Idempotent requires named resolver arguments",
            ));
        };
        let ident = &parameter.ident;
        if is_context(&input.ty) {
            context = Some(ident.clone());
            continue;
        }
        let name = input
            .attrs
            .iter()
            .flat_map(options)
            .find_map(|option| {
                let Meta::NameValue(option) = option else {
                    return None;
                };
                if !option.path.is_ident("name") {
                    return None;
                }
                match option.value {
                    Expr::Lit(value) => match value.lit {
                        Lit::Str(name) => Some(name.value()),
                        _ => None,
                    },
                    _ => None,
                }
            })
            .unwrap_or_else(|| {
                ident
                    .to_string()
                    .trim_start_matches("r#")
                    .to_lower_camel_case()
            });
        arguments.push(quote! { (#name, ::nest_idempotency::graphql::argument(&#ident)?) });
    }
    let context = context.unwrap_or_else(|| {
        let name = syn::Ident::new("__nest_idempotency_context", method.sig.ident.span());
        if let Some(FnArg::Typed(input)) = method
            .sig
            .inputs
            .iter_mut()
            .find(|input| matches!(input, FnArg::Typed(input) if is_context(&input.ty)))
        {
            input.pat = Box::new(syn::parse_quote!(#name));
        } else {
            let arg = syn::parse_quote!(#name: &::nest_idempotency::graphql::Context<'_>);
            method.sig.inputs.insert(1, arg);
        }
        name
    });
    let original = &method.block;
    let name = &method.sig.ident;
    method.block = syn::parse2(quote! {{
        ::nest_idempotency::graphql::resolve(
            #context,
            concat!(module_path!(), "::", stringify!(#owner), ".", stringify!(#name)),
            #explicit,
            #mode,
            [#(#arguments),*],
            || async #original,
        ).await
    }})?;
    Ok(())
}
