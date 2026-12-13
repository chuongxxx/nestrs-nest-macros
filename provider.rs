use crate::{controller_impl, parser::*};
use proc_macro::TokenStream;

/// Explicit native token expression for typed/custom tokens; retain the existing
/// string-literal shorthand and inferred type token when Inject is empty.
fn injection_token(args: &[proc_macro::TokenTree]) -> ParseResult<String> {
    if let Ok(name) = literal(args) {
        return Ok(format!("InjectionToken::named({name})"));
    }
    if args.len() >= 3 && ident(&args[0], "token") && punct(&args[1], '=') {
        let expression: syn::Expr = syn::parse(stream(&args[2..]))
            .map_err(|e| format!("invalid Inject token expression: {e}"))?;
        return Ok(format!(
            "({})",
            code(&tokens(quote::quote!(#expression).into()))
        ));
    }
    if syn::parse::<syn::TypePath>(stream(args)).is_ok() {
        return Ok(crate::module_impl::injection_token(&code(args)));
    }
    Err("Inject accepts a type, string, token constant or token = InjectionToken expression".into())
}

fn injected_value(ty: &str, source: &str, optional: bool, missing: &str, mismatch: &str) -> ParseResult<String> {
    let parsed = syn::parse_str::<syn::Type>(ty).map_err(|error| error.to_string())?;
    let unwrap = if matches!(parsed, syn::Type::TraitObject(_)) {
        format!("(*value.downcast::<::std::sync::Arc<{ty}>>().map_err(|_| {mismatch:?}.to_owned())?).clone()")
    } else {
        format!("value.downcast::<{ty}>().map_err(|_| {mismatch:?}.to_owned())?")
    };
    Ok(if optional {
        format!("match {source} {{ Some(value) => Some({unwrap}), None => None }}")
    } else {
        format!("{{ let value = ({source}).ok_or_else(|| {missing:?}.to_owned())?; {unwrap} }}")
    })
}

pub fn expand(
    args: TokenStream,
    input: TokenStream,
    is_controller: bool,
) -> ParseResult<TokenStream> {
    expand_with_registration(args,input,is_controller,"")
}

pub fn expand_with_registration(args:TokenStream,input:TokenStream,is_controller:bool,registration_hook:&str)->ParseResult<TokenStream>{
    let mut options = options(args, is_controller.then_some("path"))?;
    let scope = options
        .remove("scope")
        .map(|t| code(&t))
        .unwrap_or_else(|| "DEFAULT".into());
    let scope = match scope.trim_matches('"').to_ascii_uppercase().as_str() {
        "DEFAULT" | "SINGLETON" => "DEFAULT",
        "REQUEST" => "REQUEST",
        "TRANSIENT" => "TRANSIENT",
        _ => return Err("scope must be DEFAULT, REQUEST or TRANSIENT".into()),
    };
    let durable = match options.remove("durable").as_deref() {
        None => "None".to_owned(),
        Some(t) => match code(t).as_str() {
            "true" => "Some(true)".into(),
            "false" => "Some(false)".into(),
            _ => return Err("durable must be true or false".into()),
        },
    };
    let infer_lifecycle = match options.remove("lifecycle").as_deref() {
        None => true,
        Some(t) => match code(t).as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("lifecycle must be true or false".into()),
        },
    };
    let metadata_parents = take_list(&mut options, "metadata_from")?;
    let parent_constructor = options.remove("constructor_from").map(|tokens| code(&tokens));
    let parent_setup = if metadata_parents.is_empty() {
        String::new()
    } else {
        let parents = metadata_parents.iter().map(|parent| format!("<{parent} as ::nest_core::interfaces::module_definition_interface::NativeInjectable>::provider()")).collect::<Vec<_>>().join(",");
        format!(".with_metadata_from(vec![{parents}])")
    };
    let mut metadata = class_metadata(&mut options)?;
    let t = tokens(input);
    let (outer, start) = attributes(&t)?;
    let mut retained = Vec::new();
    // Collect metadata in decorator application order, but retain ordinary Rust
    // attributes in their original source order (derive/cfg/doc etc.).
    for attr in outer.iter().rev() {
        let key = match attr.name.as_str() {
            "use_guards" => Some("guards"),
            "use_pipes" => Some("pipes"),
            "use_interceptors" => Some("interceptors"),
            "use_filters" => Some("filters"),
            _ => None,
        };
        if let Some(key) = key {
            let mut entries = if let Some(value) = options.remove(key) {
                let mut previous = std::collections::BTreeMap::from([(key.to_owned(), value)]);
                take_list(&mut previous, key)?
            } else {
                Vec::new()
            };
            entries.extend(split_enhancers(&attr.args)?.iter().map(|v| code(v)));
            options.insert(
                key.into(),
                tokens(
                    format!("[{}]", entries.join(","))
                        .parse::<TokenStream>()
                        .map_err(|_| "invalid class enhancer list")?,
                ),
            );
        } else if is_controller && attr.name == "CrudResource" {
            syn::parse::<syn::Expr>(stream(&attr.args))
                .map_err(|error| format!("CrudResource expects a resource expression: {error}"))?;
            if options.insert("crud".into(), attr.args.clone()).is_some() {
                return Err("duplicate CrudResource".into());
            }
        } else if attr.name == "set_metadata" {
            metadata.push(metadata_entry(&attr.args, None)?);
        } else if attr.name == "version"
            && is_controller
            && options
                .insert("version".into(), attr.args.clone())
                .is_some()
        {
            return Err("duplicate controller version".into());
        }
    }
    for attr in &outer {
        let consumes_attribute = matches!(
            attr.name.as_str(),
            "use_guards" | "use_pipes" | "use_interceptors" | "use_filters" | "set_metadata"
        ) || (matches!(attr.name.as_str(), "version" | "CrudResource") && is_controller);
        if !consumes_attribute {
            retained.extend(attr.original.clone());
        }
    }
    retained.extend_from_slice(&t[start..]);
    let input = stream(&retained);
    let t = retained;
    let (_, mut pos) = attributes(&t)?;
    if outer
        .iter()
        .any(|a| a.name == "cfg" || a.name == "cfg_attr")
    {
        return Err("put cfg outside #[injectable]/#[controller]".into());
    }
    if t.get(pos).is_some_and(|t| ident(t, "pub")) {
        pos += 1;
        if t.get(pos)
            .is_some_and(|t| group(t, proc_macro::Delimiter::Parenthesis).is_some())
        {
            pos += 1;
        }
    }
    let is_struct = !is_controller && t.get(pos).is_some_and(|t| ident(t, "struct"));
    let is_impl = !is_struct;
    let (input, field_constructor) = if is_struct {
        struct_constructor(input)?
    } else {
        (input, None)
    };
    let (registration_type, clean, methods, public_methods, missing_parameter) = if is_struct {
        (
            RegistrationType::from_struct(input.clone())?,
            input,
            Vec::new(),
            Vec::new(),
            None,
        )
    } else {
        parse_impl(input, infer_lifecycle, parent_constructor.is_none())?
    };
    let ty = &registration_type.ty;
    for method in &methods {
        for attr in method
            .attrs
            .iter()
            .rev()
            .filter(|a| a.name == "set_metadata")
        {
            metadata.push(metadata_entry(&attr.args, Some(&method.name))?);
        }
    }
    let public_methods = public_methods
        .iter()
        .map(|name| format!("{name:?}.to_owned()"))
        .collect::<Vec<_>>()
        .join(",");
    let method_setup = if is_impl {
        format!(".with_public_methods(vec![{public_methods}])")
    } else {
        String::new()
    };
    let lifecycle = lifecycle(&methods, &registration_type)?;
    let mut property_specs = properties(&methods, &registration_type)?;
    let mut prototype_setup = String::new();
    if let Some(fields) = &field_constructor {
        property_specs.extend(fields.properties.iter().cloned());
        if !fields.properties.is_empty() && fields.dependencies.is_empty() {
            prototype_setup = format!(".withPropertyPrototype::<Self>(|| {})", fields.expression);
        }
    }
    let properties = property_specs.join(",");
    let constructors = methods
        .iter()
        .filter(|m| m.attrs.iter().any(|a| a.name == "inject"))
        .collect::<Vec<_>>();
    if constructors.len() > 1 {
        return Err("only one #[inject] constructor is supported".into());
    }
    if let Some(parent) = &parent_constructor {
        syn::parse_str::<syn::Type>(parent).map_err(|e| e.to_string())?;
        if !constructors.is_empty() || field_constructor.is_some() {
            return Err("constructor_from cannot be combined with a local injection constructor".into());
        }
        if parent == ty {
            return Err("constructor_from cannot refer to the same type".into());
        }
    } else if constructors.is_empty() && field_constructor.is_none() {
        if let Some(index) = missing_parameter {
                metadata.push(format!(r#"::nest_core::interfaces::module_definition_interface::NativeMetadataEntry {{
                    key: "nest:missing_constructor_param".into(), method: None,
                    value: ::nest_core::common::MetadataValue::Number({index}f64)
                }}"#));
        }
    }
    let metadata = metadata.join(",");
    let mut dependencies = Vec::new();
    let mut values = Vec::new();
    let call = if let Some(ctor) = constructors.first() {
        if ctor.receiver {
            return Err("#[inject] constructor cannot take self".into());
        }
        let attr = attr_one(&ctor.attrs, "inject")?.unwrap();
        let fallible = match code(&attr.args).as_str() {
            "" => false,
            "fallible" => true,
            _ => return Err("constructor syntax is #[inject] or #[inject(fallible)]".into()),
        };
        if ctor
            .attrs
            .iter()
            .any(|a| ROUTE_ATTRS.contains(&a.name.as_str()) && !non_route_attribute(a))
        {
            return Err("constructor cannot be a route".into());
        }
        for (i, p) in ctor.args.iter().enumerate() {
            if p.attrs
                .iter()
                .any(|a| a.name != "inject" && a.name != "optional")
            {
                return Err("constructor parameters only accept #[inject(\"token\")]".into());
            }
            let inner = wrapped_type(&p.ty, "Option");
            let optional = inner.is_some();
            validate_optional(&p.attrs, optional)?;
            let declared = if attr_one(&p.attrs, "inject")?.is_some() {
                ".selfDeclared()"
            } else {
                ""
            };
            if let Some(forward) = wrapped_type(inner.as_deref().unwrap_or(&p.ty), "ForwardRef") {
                let (dependency, convert) = deferred_dependency(
                    &forward,
                    &p.attrs,
                    optional,
                    "__nest_args.next().flatten()",
                )?;
                dependencies.push(format!("{dependency}{declared}"));
                values.push(convert);
                continue;
            }
            let arc = wrapped_type(inner.as_deref().unwrap_or(&p.ty), "Arc").ok_or(
                "constructor dependencies must be Arc<T>, Option<Arc<T>>, ForwardRef<T> or Option<ForwardRef<T>>",
            )?;
            let dependency_type = code(&arc);
            let token =
                if let Some(a) = attr_one(&p.attrs, "inject")?.filter(|a| !a.args.is_empty()) {
                    injection_token(&a.args)?
                } else {
                    format!("InjectionToken::reflected::<{dependency_type}>()")
                };
            let kind = if optional { "optional" } else { "required" };
            dependencies.push(format!("DependencySpec::{kind}({token}){declared}"));
            let mismatch = format!("dependency {i} for {ty}: expected {dependency_type}");
            let missing = format!("dependency {i} for {ty} is missing");
            values.push(injected_value(&dependency_type, "__nest_args.next().flatten()", optional, &missing, &mismatch)?);
        }
        format!(
            "{}{}{}",
            registration_type.static_call(&ctor.call_name, &values.join(",")),
            if ctor.asynchronous { ".await" } else { "" },
            if fallible { "?" } else { "" }
        )
    } else if let Some(fields) = &field_constructor {
        dependencies.extend(fields.dependencies.iter().cloned());
        // Only used to decide whether the generated factory needs an argument iterator.
        values.extend(fields.dependencies.iter().map(|_| String::new()));
        fields.expression.clone()
    } else {
        "<Self as ::std::default::Default>::default()".into()
    };
    let route_setup = if is_controller {
        let has_http = options.contains_key("crud") || methods.iter().any(|m| {
            m.attrs
                .iter()
                .any(|a| controller_impl::VERBS.contains(&a.name.as_str()))
        });
        let mut external_options = std::collections::BTreeMap::new();
        let mut shared_class = std::collections::BTreeSet::new();
        for name in ["guards", "pipes", "interceptors", "filters"] {
            let explicit = options.remove(&format!("external_{name}"));
            // Guard, pipe and interceptor share native ABIs. Reuse their
            // class metadata for mixed controllers unless an explicit external
            // list is provided. HTTP and external exception filters differ.
            let ordinary = if has_http {
                if name == "filters" {
                    None
                } else {
                    options.get(name).cloned()
                }
            } else {
                options.remove(name)
            };
            if !has_http && ordinary.is_some() && explicit.is_some() {
                return Err(format!("duplicate external class enhancer list: {name}"));
            }
            if has_http && explicit.is_none() && ordinary.is_some() {
                shared_class.insert(name.to_owned());
            }
            if let Some(value) = explicit.or(ordinary) {
                external_options.insert(name.to_owned(), value);
            }
        }
        let external = controller_impl::generate_external_for(
            &mut external_options,
            &methods,
            true,
            &shared_class,
        )?;
        controller_impl::generate(&mut options, &methods, &registration_type)? + &external
    } else {
        if methods.iter().any(|m| {
            m.attrs.iter().any(|a| {
                ROUTE_ATTRS.contains(&a.name.as_str())
                    && !non_route_attribute(a)
                    && !matches!(
                        a.name.as_str(),
                        "use_guards" | "use_pipes" | "use_interceptors" | "use_filters"
                    )
            })
        }) {
            return Err("route attributes require #[controller]".into());
        }
        controller_impl::generate_external(&mut options, &methods)?
    };
    if !options.is_empty() {
        return Err(format!(
            "unsupported options: {}",
            options.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let arg_init = if values.is_empty() {
        String::new()
    } else {
        "let mut __nest_args = __nest_args.into_iter();".to_owned()
    };
    let (impl_generics, where_clause) = registration_type.impl_parts_with_defaults(
        constructors.is_empty() && field_constructor.is_none() && parent_constructor.is_none(),
        field_constructor
            .as_ref()
            .map_or(&[][..], |fields| fields.defaults.as_slice()),
    );
    let construction = if let Some(parent) = parent_constructor {
        format!(r#"
            let mut constructor = ::nest_core::injector::injector::Injector::getConstructorOwner::<{parent}>()
                .inherited::<{parent}, Self>();
            constructor.properties.extend(Vec::<::nest_core::injector::instance_wrapper::PropertyDependencySpec>::from([{properties}]));
        "#)
    } else {
        format!(r#"
            let constructor = NativeConstructor {{
                dependencies: vec![{deps}], properties: vec![{properties}],
                factory: ::std::sync::Arc::new(|__nest_args| Box::pin(async move {{
                    {arg_init}
                    let instance: Self = {call};
                    Ok(::std::sync::Arc::new(instance) as Instance)
                }})),
            }};
        "#, deps = dependencies.join(","))
    };
    let generated = format!(
        r#"
        impl {impl_generics} ::nest_core::interfaces::module_definition_interface::NativeInjectable for {ty} {where_clause} {{
            fn provider() -> ::nest_core::interfaces::module_definition_interface::NativeProvider {{
                use ::nest_core::injector::instance_wrapper::{{DependencySpec, InjectionToken, Instance, NativeConstructor, Scope}};
                use ::nest_core::injector::module::ProviderRegistration;
                use ::nest_core::interfaces::module_definition_interface::NativeProvider;
                {registration_hook}
                let registration = ProviderRegistration::class::<Self>(::std::any::type_name::<Self>(), Scope::{scope}, {durable});
                {construction}
                let provider = NativeProvider::new(registration).with_constructor(constructor){parent_setup}.with_metadata(vec![{metadata}]){method_setup}{prototype_setup};
                {lifecycle}
                {route_setup}
                provider
            }}
        }}
    "#
    );
    let marker = if is_controller {
        format!(
            "impl {impl_generics} ::nest_core::interfaces::module_definition_interface::NativeController for {ty} {where_clause} {{}}"
        )
    } else {
        String::new()
    };
    append(clean, generated + &marker)
}

struct FieldConstructor {
    dependencies: Vec<String>,
    properties: Vec<String>,
    expression: String,
    defaults: Vec<syn::Type>,
}
/// Rust fields are initialized before Arc publication. A field-level Inject
/// therefore contributes a constructor dependency, unlike a mutable JS property.
/// Ordinary fields use Default only in this explicitly selected field-injection
/// mode. Structs without helper attributes keep their existing whole-Default path.
fn struct_constructor(input: TokenStream) -> ParseResult<(TokenStream, Option<FieldConstructor>)> {
    use quote::ToTokens;
    let mut item: syn::ItemStruct = syn::parse(input.clone()).map_err(|e| e.to_string())?;
    let named = matches!(&item.fields, syn::Fields::Named(_));
    let mut dependencies = Vec::new();
    let mut defaults = Vec::new();
    let mut values = Vec::new();
    let mut selected = false;
    let mut properties = Vec::new();
    for (index, field) in item.fields.iter_mut().enumerate() {
        let mut attr_tokens = TokenStream::new();
        for attr in &field.attrs {
            attr_tokens.extend(TokenStream::from(attr.to_token_stream()));
        }
        let (attrs, _) = attributes(&tokens(attr_tokens))?;
        let injection = attr_one(&attrs, "inject")?;
        let optional_attr = attr_one(&attrs, "optional")?;
        if attrs.iter().any(|a| {
            ROUTE_ATTRS.contains(&a.name.as_str())
                && !matches!(a.name.as_str(), "inject" | "optional")
        }) {
            return Err(
                "only Inject and Optional are supported on injectable struct fields".into(),
            );
        }
        let mut value = String::new();
        if injection.is_some() || optional_attr.is_some() {
            selected = true;
            let ty = tokens(field.ty.to_token_stream().into());
            let cell = wrapped_type(&ty, "OnceLock");
            let field_ty = cell.as_deref().unwrap_or(&ty);
            let optional_ty = wrapped_type(field_ty, "Option");
            let optional = optional_ty.is_some();
            validate_optional(&attrs, optional)?;
            let target = optional_ty.as_deref().unwrap_or(field_ty);
            let source = if cell.is_some() { "value" } else { "__nest_args.next().flatten()" };
            let (dependency, conversion) = if let Some(forward) = wrapped_type(target, "ForwardRef")
            {
                deferred_dependency(&forward, &attrs, optional, source)?
            } else {
                let dep = code(&wrapped_type(target, "Arc").ok_or("injected field must be Arc<T>, Option<Arc<T>>, ForwardRef<T> or Option<ForwardRef<T>>")?);
                let token = if let Some(attr) = injection.filter(|a| !a.args.is_empty()) {
                    injection_token(&attr.args)?
                } else {
                    format!("InjectionToken::reflected::<{dep}>()")
                };
                let kind = if optional { "optional" } else { "required" };
                let mismatch = format!("injected field {index} has wrong type; expected {dep}");
                let missing = format!("injected field {index} missing");
                let convert = injected_value(&dep, source, optional, &missing, &mismatch)?;
                (format!("DependencySpec::{kind}({token})"), convert)
            };
            let dependency = if injection.is_some() {
                format!("{dependency}.selfDeclared()")
            } else {
                dependency
            };
            if cell.is_some() {
                let key = field.ident.as_ref().map(ToString::to_string).unwrap_or_else(|| index.to_string());
                properties.push(format!(r#"::nest_core::injector::instance_wrapper::PropertyDependencySpec {{
                    key: {key:?}.to_owned(), dependency: {dependency},
                    setter: ::std::sync::Arc::new(|instance, value| {{
                        let target = instance.downcast_ref::<Self>().ok_or("property target type mismatch")?;
                        target.{key}.set({conversion}).map_err(|_| "property already initialized".to_owned())
                    }})
                }}"#));
                value.push_str("::std::sync::OnceLock::new()");
            } else {
                dependencies.push(dependency);
                value.push_str(&conversion);
            }
            field.attrs.retain(|attr| {
                !matches!(attribute_name(attr.path()).as_str(), "inject" | "optional")
            });
        } else {
            defaults.push(field.ty.clone());
            value.push_str("::std::default::Default::default()");
        }
        if let Some(name) = &field.ident {
            values.push(format!("{name}: {value}"));
        } else {
            values.push(value);
        }
    }
    if !selected {
        return Ok((input, None));
    }
    let expression = if named {
        format!("Self {{ {} }}", values.join(","))
    } else {
        format!("Self({})", values.join(","))
    };
    Ok((
        item.into_token_stream().into(),
        Some(FieldConstructor {
            dependencies,
            properties,
            expression,
            defaults,
        }),
    ))
}

fn lifecycle(methods: &[Method], registration_type: &RegistrationType) -> ParseResult<String> {
    let ty = &registration_type.ty;
    let mut slots = Vec::new();
    for (attr, field) in [
        ("on_module_init", "onModuleInit"),
        ("on_module_destroy", "onModuleDestroy"),
        ("on_application_bootstrap", "onApplicationBootstrap"),
        ("before_application_shutdown", "beforeApplicationShutdown"),
        ("on_application_shutdown", "onApplicationShutdown"),
    ] {
        let mut hits = methods
            .iter()
            .filter(|m| m.attrs.iter().any(|a| a.name == attr));
        let Some(m) = hits.next() else {
            continue;
        };
        if hits.next().is_some() {
            return Err(format!("duplicate lifecycle hook {attr}"));
        }
        if !m.receiver
            || m.attrs.iter().any(|a| {
                a.name == "inject"
                    || (ROUTE_ATTRS.contains(&a.name.as_str()) && !non_route_attribute(a))
            })
            || m.attrs
                .iter()
                .filter(|a| HOOK_ATTRS.contains(&a.name.as_str()))
                .count()
                != 1
        {
            return Err(format!("{attr} must annotate a standalone &self method"));
        }
        let a = attr_one(&m.attrs, attr)?.unwrap();
        let fallible = match code(&a.args).as_str() {
            "" => false,
            "fallible" => true,
            _ => return Err(format!("{attr} only accepts fallible")),
        };
        let signal = matches!(
            attr,
            "before_application_shutdown" | "on_application_shutdown"
        );
        if m.args.len() > usize::from(signal) || m.args.iter().any(|p| !p.attrs.is_empty()) {
            return Err(format!(
                "{attr} accepts only &self{}",
                if signal {
                    " and optionally signal: Option<String>"
                } else {
                    ""
                }
            ));
        }
        let call = format!(
            "{}{}",
            registration_type.receiver_call(
                &m.call_name,
                "&*instance",
                if m.args.is_empty() { "" } else { "signal" }
            ),
            if m.asynchronous { ".await" } else { "" }
        );
        let result = if m.inferred_lifecycle {
            format!("::nest_core::hooks::IntoHookResult::into_hook_result({call})")
        } else if fallible {
            format!("let result: Result<(), String> = {call}; result")
        } else {
            format!("let (): () = {call}; Ok(())")
        };
        slots.push(format!("{field}: Some(::std::sync::Arc::new(|instance, signal| Box::pin(async move {{ let instance = instance.downcast::<{ty}>().map_err(|_| \"lifecycle instance type mismatch\".to_owned())?; {result} }})))"));
    }
    if slots.is_empty() {
        Ok(String::new())
    } else {
        let remaining = if slots.len() == 5 {
            ""
        } else {
            ", ..Default::default()"
        };
        Ok(format!(
            "let provider = provider.with_lifecycle(::nest_core::hooks::NativeLifecycle {{ {}{remaining} }});",
            slots.join(",")
        ))
    }
}

fn properties(
    methods: &[Method],
    registration_type: &RegistrationType,
) -> ParseResult<Vec<String>> {
    let ty = &registration_type.ty;
    let mut properties = vec![];
    for method in methods {
        let Some(attr) = attr_one(&method.attrs, "inject_property")? else {
            continue;
        };
        if !method.receiver
            || method.asynchronous
            || method.args.len() != 1
            || method.attrs.iter().any(|a| {
                a.name == "inject"
                    || HOOK_ATTRS.contains(&a.name.as_str())
                    || (ROUTE_ATTRS.contains(&a.name.as_str()) && !non_route_attribute(a))
            })
        {
            return Err("#[inject_property] requires a synchronous &self setter with exactly one dependency argument".into());
        }
        let fallible = match code(&attr.args).as_str() {
            "" => false,
            "fallible" => true,
            _ => return Err("inject_property only accepts fallible".into()),
        };
        let p = &method.args[0];
        if p.attrs
            .iter()
            .any(|a| a.name != "inject" && a.name != "optional")
        {
            return Err("property dependency only accepts #[inject(\"token\")]".into());
        }
        let optional_type = wrapped_type(&p.ty, "Option");
        let optional = optional_type.is_some();
        validate_optional(&p.attrs, optional)?;
        let target = optional_type.as_deref().unwrap_or(&p.ty);
        let (dependency, convert) = if let Some(forward) = wrapped_type(target, "ForwardRef") {
            deferred_dependency(&forward, &p.attrs, optional, "value")?
        } else {
            let dep = code(&wrapped_type(target, "Arc")
                .ok_or("property dependency must be Arc<T>, Option<Arc<T>>, ForwardRef<T> or Option<ForwardRef<T>>")?);
            let token =
                if let Some(a) = attr_one(&p.attrs, "inject")?.filter(|a| !a.args.is_empty()) {
                    injection_token(&a.args)?
                } else {
                    format!("InjectionToken::reflected::<{dep}>()")
                };
            let kind = if optional { "optional" } else { "required" };
            let convert = injected_value(&dep, "value", optional, "property dependency missing", "property dependency type mismatch")?;
            (format!("DependencySpec::{kind}({token})"), convert)
        };
        let name = &method.name;
        let call = registration_type.receiver_call(&method.call_name, "target", "argument");
        let result = if fallible {
            format!("let result: Result<(), String> = {call}; result")
        } else {
            format!("let (): () = {call}; Ok(())")
        };
        properties.push(format!("::nest_core::injector::instance_wrapper::PropertyDependencySpec {{ key: {name:?}.to_owned(), dependency: {dependency}, setter: ::std::sync::Arc::new(|instance, value| {{ let target=instance.downcast_ref::<{ty}>().ok_or_else(|| \"property target type mismatch\".to_owned())?; let argument={convert}; {result} }}) }}"));
    }
    Ok(properties)
}

fn validate_optional(attrs: &[Attribute], optional: bool) -> ParseResult<()> {
    if let Some(a) = attr_one(attrs, "optional")? {
        if !a.args.is_empty() {
            return Err("Optional does not take arguments".into());
        }
        if !optional {
            return Err("Optional requires Option<Arc<T>> or Option<ForwardRef<T>>".into());
        }
    }
    Ok(())
}

/// ForwardRef is represented by a real typed native descriptor; optionality
/// modifies lookup only and must not turn it into an eagerly resolved Arc.
fn deferred_dependency(
    ty: &[proc_macro::TokenTree],
    attrs: &[Attribute],
    optional: bool,
    source: &str,
) -> ParseResult<(String, String)> {
    let ty = code(ty);
    let token = if let Some(a) = attr_one(attrs, "inject")?.filter(|a| !a.args.is_empty()) {
        injection_token(&a.args)?
    } else {
        format!("InjectionToken::reflected::<{ty}>()")
    };
    let kind = if optional {
        "optionalForwardRef"
    } else {
        "forwardRef"
    };
    let convert = if optional {
        format!(
            "match {source} {{ Some(v) => Some((*v.downcast::<::nest_core::ForwardRef<{ty}>>().map_err(|_| \"forwardRef type mismatch\".to_owned())?).clone()), None => None }}"
        )
    } else {
        format!(
            "(*({source}).ok_or_else(|| \"forwardRef missing\".to_owned())?.downcast::<::nest_core::ForwardRef<{ty}>>().map_err(|_| \"forwardRef type mismatch\".to_owned())?).clone()"
        )
    };
    Ok((format!("DependencySpec::{kind}::<{ty}>({token})"), convert))
}
