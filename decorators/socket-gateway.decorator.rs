use proc_macro::TokenStream;
use quote::quote;
use syn::{Expr, ImplItem, ItemImpl, LitStr, Meta, Token, parse::Parser, punctuated::Punctuated};

pub fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream, String> {
    let mut item = syn::parse::<ItemImpl>(input).map_err(|e| e.to_string())?;
    let mut namespace: Expr = syn::parse_quote!("/");
    let mut options = Vec::new();
    for opt in Punctuated::<Meta, Token![,]>::parse_terminated
        .parse(args)
        .map_err(|e| e.to_string())?
    {
        match opt {
            Meta::NameValue(pair) if pair.path.is_ident("namespace") => namespace = pair.value,
            other => options.push(other),
        }
    }
    let mut handlers = Vec::new();
    for part in &mut item.items {
        let ImplItem::Fn(method) = part else { continue };
        let Some(pos) = method
            .attrs
            .iter()
            .position(|a| a.path().is_ident("SubscribeMessage"))
        else {
            continue;
        };
        let event = method
            .attrs
            .remove(pos)
            .parse_args::<Expr>()
            .map_err(|e| e.to_string())?;
        let name = &method.sig.ident;
        let label = LitStr::new(&name.to_string(), name.span());
        let mut arguments = Vec::new();
        for arg in &mut method.sig.inputs {
            let syn::FnArg::Typed(arg) = arg else {
                continue;
            };
            let Some(i) = arg.attrs.iter().position(|a| {
                ["MessageBody", "ConnectedSocket", "GatewayContext"]
                    .iter()
                    .any(|s| a.path().is_ident(s))
            }) else {
                return Err(format!(
                    "{name}: use #[MessageBody], #[ConnectedSocket] or #[GatewayContext]"
                ));
            };
            let attr = arg.attrs.remove(i);
            arguments.push(if attr.path().is_ident("ConnectedSocket") {
                quote!(ctx.client.clone())
            } else if attr.path().is_ident("GatewayContext") {
                quote!(ctx.clone())
            } else if matches!(&attr.meta, Meta::Path(_)) {
                quote!(data.clone())
            } else {
                let key = attr.parse_args::<Expr>().map_err(|e| e.to_string())?;
                quote!(data.get(#key).cloned().unwrap_or_default())
            });
        }
        let wait = method.sig.asyncness.map(|_| quote!(.await));
        handlers.push(quote!{
            gateway=gateway.subscribeScopedMessage(#event,::nest_websockets::WsContextCreator::<Self>::new(app,#label)?,
            |host,data,ctx|async move{::nest_websockets::IntoGatewayReply::into_reply(host.#name(#(#arguments),*)#wait)});
        });
    }
    let hook = quote! {
        ::nest_websockets::GatewayMetadataExplorer::define::<Self>(|app|{
            let mut gateway=::nest_websockets::Gateway::new(#namespace);
            #(#handlers)*
            Ok(gateway)
        });
    };
    crate::provider::expand_with_registration(
        quote!(#(#options),*).into(),
        quote!(#item).into(),
        false,
        &hook.to_string(),
    )
}
