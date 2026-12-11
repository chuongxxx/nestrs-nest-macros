use crate::parser::*;
use proc_macro::TokenStream;
pub fn expand(args: TokenStream, input: TokenStream) -> ParseResult<TokenStream> {
    let mut opts = options(args, None)?;
    let t = tokens(input.clone());
    let (attrs, n) = attributes(&t)?;
    if attrs
        .iter()
        .any(|a| a.name == "cfg" || a.name == "cfg_attr")
    {
        return Err("put cfg outside #[module]".into());
    }
    let global_attr = attr_one(&attrs, "global")?;
    if let Some(a) = global_attr {
        if !a.args.is_empty() {
            return Err("Global does not take arguments".into());
        }
        if opts.contains_key("global") {
            return Err("Global and module global option cannot be combined".into());
        }
        opts.insert("global".into(), vec![]);
    }
    let input = stream(
        &attrs
            .iter()
            .filter(|a| !matches!(a.name.as_str(), "global" | "set_metadata"))
            .flat_map(|a| a.original.clone())
            .chain(t[n..].iter().cloned())
            .collect::<Vec<_>>(),
    );
    let mut pos = n;
    if t.get(pos).is_some_and(|x| ident(x, "pub")) {
        pos += 1;
        if t.get(pos)
            .is_some_and(|x| group(x, proc_macro::Delimiter::Parenthesis).is_some())
        {
            pos += 1;
        }
    }
    if !t.get(pos).is_some_and(|x| ident(x, "struct")) {
        return Err("#[module] must annotate a struct".into());
    }
    let registration_type = RegistrationType::from_struct(input.clone())?;
    let name = &registration_type.ty;
    let injectable = match opts.remove("injectable").as_deref() {
        None => false,
        Some([]) => true,
        Some(t) => match code(t).as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("injectable must be true or false".into()),
        },
    };
    let (impl_generics, mut where_clause) = registration_type.impl_parts(!injectable);
    let module_constructor = if injectable {
        where_clause = format!(
            "{}, Self: ::nest_core::interfaces::module_definition_interface::NativeInjectable",
            where_clause.trim_end().trim_end_matches(',')
        );
        "ModuleMetadata::fromInjectable::<Self>()"
    } else {
        "ModuleMetadata::new::<Self>(::std::any::type_name::<Self>())"
    };
    let mut imports = take_list(&mut opts, "imports")?
        .iter()
        .map(|t| format!("::nest_core::interfaces::module_definition_interface::ModuleDefinition::Forward(::nest_core::interfaces::module_definition_interface::ForwardReference::new(|| Ok(<{t} as NativeModule>::definition())))"))
        .collect::<Vec<_>>();
    imports.extend(take_list(&mut opts, "dynamic_imports")?);
    let mut providers = take_list(&mut opts, "providers")?
        .iter()
        .map(|t| format!("<{t} as NativeInjectable>::provider()"))
        .collect::<Vec<_>>();
    providers.extend(take_list(&mut opts, "custom_providers")?);
    let controllers = take_list(&mut opts, "controllers")?
        .iter()
        .map(|t| format!("{{ fn assert_controller<T: ::nest_core::interfaces::module_definition_interface::NativeController>() {{}} assert_controller::<{t}>(); <{t} as NativeInjectable>::provider() }}"))
        .collect::<Vec<_>>();
    let mut exports = take_list(&mut opts, "exports")?
        .iter()
        .map(|t| format!("InjectionToken::of::<{t}>()"))
        .collect::<Vec<_>>();
    exports.extend(take_list(&mut opts, "custom_exports")?);
    let global = match opts.remove("global").as_deref() {
        None => false,
        Some([]) => true,
        Some(t) => match code(t).as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("global must be true or false".into()),
        },
    };
    let middleware = match opts.remove("middleware").as_deref() {
        None => false,
        Some([]) => true,
        Some(t) => match code(t).as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("middleware must be true or false".into()),
        },
    };
    let middleware_config = if middleware {
        "metadata = metadata.withMiddleware::<Self>();"
    } else {
        ""
    };
    let mut meta = class_metadata(&mut opts)?;
    for attr in attrs.iter().rev().filter(|a| a.name == "set_metadata") {
        meta.push(metadata_entry(&attr.args, None)?);
    }
    let meta = meta.join(",");
    let path = opts
        .remove("path")
        .map(|t| {
            if let Ok(p) = literal(&t) {
                return Ok(format!("vec![({p}).to_owned()]"));
            }
            let parts = list(&t)?;
            if parts.is_empty() {
                return Err("module path list cannot be empty".to_owned());
            }
            let paths = parts
                .iter()
                .map(|p| literal(p).map(|p| format!("({p}).to_owned()")))
                .collect::<ParseResult<Vec<_>>>()?;
            Ok(format!("vec![{}]", paths.join(",")))
        })
        .transpose()?
        .unwrap_or_else(|| "vec![]".into());
    if !opts.is_empty() {
        return Err(format!(
            "unsupported module options: {}",
            opts.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let generated = format!(
        r#"
        impl {impl_generics} ::nest_core::interfaces::module_definition_interface::NativeModule for {name} {where_clause} {{
            fn definition() -> ::nest_core::interfaces::module_definition_interface::ModuleDefinition {{
                use ::nest_core::interfaces::module_definition_interface::{{NativeModule, NativeInjectable, ModuleDefinition, ModuleMetadata}};
                use ::nest_core::injector::instance_wrapper::InjectionToken;
                let mut metadata = {module_constructor};
                metadata.imports = vec![{imports}];
                metadata.providers = vec![{providers}];
                metadata.controllers = vec![{controllers}];
                metadata.exports = vec![{exports}];
                metadata.global = {global};
                metadata.modulePath = {path};
                metadata.module = metadata.module.with_metadata(vec![{meta}]);
                {middleware_config}
                ModuleDefinition::static_module(metadata)
            }}
        }}
    "#,
        imports = imports.join(","),
        providers = providers.join(","),
        controllers = controllers.join(","),
        exports = exports.join(",")
    );
    append(input, generated)
}
