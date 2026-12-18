use quote::quote;
use syn::{Expr, FnArg, Ident, ImplItemFn, Pat, fold::Fold, parse_quote};

/// Only rewrite calls rooted at the configure parameter. Leave function
/// middleware and other objects' apply methods to ordinary Rust resolution.
struct MiddlewareCalls(Ident);

impl Fold for MiddlewareCalls {
    fn fold_expr(&mut self, expr: Expr) -> Expr {
        if let Expr::MethodCall(call) = &expr
            && call.method == "apply"
            && call.turbofish.is_none()
            && matches!(&*call.receiver, Expr::Path(p) if p.path.is_ident(&self.0))
            && call.args.len() == 1
            && let Expr::Path(class) = &call.args[0]
            && let Some(last) = class.path.segments.last()
            && last.ident.to_string().starts_with(char::is_uppercase)
        {
            let consumer = &call.receiver;
            return parse_quote!(#consumer.applyClass::<#class>()?);
        }
        syn::fold::fold_expr(self, expr)
    }
}

pub(crate) fn expand(mut method: ImplItemFn) -> syn::Result<proc_macro2::TokenStream> {
    let sig = &mut method.sig;
    let mut args = sig.inputs.iter();
    let (Some(FnArg::Receiver(_)), Some(FnArg::Typed(input)), None) =
        (args.next(), args.next(), args.next())
    else {
        return Err(syn::Error::new_spanned(
            sig,
            "expected configure(&self, consumer: &mut MiddlewareBuilder)",
        ));
    };
    if sig.ident != "configure" {
        return Err(syn::Error::new_spanned(&sig.ident, "expected configure"));
    }
    let Pat::Ident(name) = &*input.pat else {
        return Err(syn::Error::new_spanned(
            &input.pat,
            "expected a named consumer",
        ));
    };
    let mut calls = MiddlewareCalls(name.ident.clone());
    sig.inputs
        .push(parse_quote!(_: ::nest_core::injector::module_ref::ModuleRef));
    method.block = calls.fold_block(method.block);
    Ok(quote!(#method))
}
