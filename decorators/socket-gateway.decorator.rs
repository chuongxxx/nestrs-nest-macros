use proc_macro::TokenStream;
use quote::quote;
use syn::{Expr, ImplItem, ItemImpl, LitStr, Meta, Token, parse::Parser, punctuated::Punctuated};

pub fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream, String> {
    let mut item = syn::parse::<ItemImpl>(input).map_err(|e| e.to_string())?;
    let mut namespace: Expr = syn::parse_quote!("/");
    let mut port: Expr = syn::parse_quote!(0);
    let mut options = Vec::new();
    let mut bind_host = None;
    for opt in Punctuated::<Meta, Token![,]>::parse_terminated
        .parse(args)
        .map_err(|e| e.to_string())?
    {
        match opt {
            Meta::NameValue(pair) if pair.path.is_ident("namespace") => namespace = pair.value,
            Meta::NameValue(pair) if pair.path.is_ident("port") => port = pair.value,
            Meta::NameValue(pair) if pair.path.is_ident("host") => {
                let host = pair.value;
                bind_host = Some(quote!(gateway=gateway.withHost(#host);));
            }
            other => options.push(other),
        }
    }
    let mut handlers = Vec::new();
    for part in &mut item.items {
        let ImplItem::Fn(method) = part else { continue };
        let name = &method.sig.ident;
        let lifecycle = name.to_string();
        if matches!(
            lifecycle.as_str(),
            "handleConnection" | "handleDisconnect" | "afterInit"
        ) {
            let label = LitStr::new(&lifecycle, name.span());
            let wait = method.sig.asyncness.map(|_| quote!(.await));
            let arg = if method.sig.inputs.len() == 1 {
                quote!()
            } else {
                quote!(value)
            };
            if lifecycle == "afterInit" {
                handlers.push(quote!{
 let binding=::std::sync::Arc::new(::nest_websockets::WsContextCreator::<Self>::new(app,#label)?);
 gateway=gateway.afterInit(move|value|{
 let binding=binding.clone();
 async move{
 let host=binding.singleton().map_err(::nest_websockets::WsException::new)?;
 ::nest_websockets::IntoGatewayReply::into_reply(host.#name(#arg)#wait).map(|_|())
 }
 });
 });
            } else {
                let hook = if lifecycle == "handleConnection" {
                    quote!(onConnection)
                } else {
                    quote!(onDisconnect)
                };
                handlers.push(quote!{
 let binding=::std::sync::Arc::new(::nest_websockets::WsContextCreator::<Self>::new(app,#label)?);
 gateway=gateway.#hook(move|value|{
 let binding=binding.clone();
 async move{
 let id=binding.getContextId(&value).map_err(::nest_websockets::WsException::new)?;
 let host=binding.resolve(&id).await.map_err(::nest_websockets::WsException::new)?;
 ::nest_websockets::IntoGatewayReply::into_reply(host.#name(#arg)#wait).map(|_|())
 }
 });
 });
            }
            continue;
        }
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
        let mut manual = false;
        for arg in &mut method.sig.inputs {
            let syn::FnArg::Typed(arg) = arg else {
                continue;
            };
            let Some(i) = arg.attrs.iter().position(|a| {
                ["MessageBody", "ConnectedSocket", "GatewayContext", "Ack"]
                    .iter()
                    .any(|s| a.path().is_ident(s))
            }) else {
                return Err(format!(
                    "{name}: use #[MessageBody], #[ConnectedSocket] or #[GatewayContext]"
                ));
            };
            let attr = arg.attrs.remove(i);
            arguments.push(if attr.path().is_ident("ConnectedSocket") {
                quote!(::nest_websockets::ConnectedSocket(&ctx))
            } else if attr.path().is_ident("Ack") {
                manual = true;
                quote!(ctx.ack.clone())
            } else if attr.path().is_ident("GatewayContext") {
                quote!(ctx.clone())
            } else if matches!(&attr.meta, Meta::Path(_)) {
                quote!(data.clone())
            } else {
                let key = attr.parse_args::<Expr>().map_err(|e| e.to_string())?;
                quote!(::nest_websockets::MessageBody(&data,#key))
            });
        }
        let wait = method.sig.asyncness.map(|_| quote!(.await));
        handlers.push(quote!{
            gateway=gateway.subscribeScopedMessage(#event,::nest_websockets::WsContextCreator::<Self>::new(app,#label)?,
            |host,data,ctx|async move{
 let reply=::nest_websockets::IntoGatewayReply::into_reply(host.#name(#(#arguments),*)#wait)?;
 Ok(if #manual{::nest_websockets::GatewayReply::None}else{reply})
 });
        });
    }
    let hook = quote! {
        ::nest_websockets::GatewayMetadataExplorer::define::<Self>(|app|{
            let mut gateway=::nest_websockets::createGateway::<Self>(#namespace,#port)?;#bind_host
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
