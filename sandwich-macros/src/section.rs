//! `#[derive(Section)]`: a `sandwich::FromEnv` impl for a struct of
//! `#[env("NAME")]` fields.

use proc_macro2::TokenStream as TokenStream2;
use quote::{quote, quote_spanned};
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{
    Data, DeriveInput, Error, Expr, ExprLit, Fields, GenericArgument, Lit, LitStr, PathArguments,
    Token, Type,
};

enum Kind<'a> {
    Plain,
    Option(&'a Type),
    Vec(&'a Type),
}

/// `Option<T>` / `Vec<T>` by the last path segment, else plain.
fn kind(ty: &Type) -> Kind<'_> {
    let Type::Path(p) = ty else {
        return Kind::Plain;
    };
    let Some(seg) = p.path.segments.last() else {
        return Kind::Plain;
    };
    let PathArguments::AngleBracketed(args) = &seg.arguments else {
        return Kind::Plain;
    };
    let mut types = args.args.iter().filter_map(|a| match a {
        GenericArgument::Type(t) => Some(t),
        _ => None,
    });
    let (Some(inner), None) = (types.next(), types.next()) else {
        return Kind::Plain;
    };
    if seg.ident == "Option" {
        Kind::Option(inner)
    } else if seg.ident == "Vec" {
        Kind::Vec(inner)
    } else {
        Kind::Plain
    }
}

/// The `ValueKind` variant for a (non-`Option`, non-`Vec`) field type.
fn value_kind(ty: &Type) -> &'static str {
    let Type::Path(p) = ty else {
        return "Custom";
    };
    let Some(seg) = p.path.segments.last() else {
        return "Custom";
    };
    if seg.ident == "Secret" {
        if let PathArguments::AngleBracketed(args) = &seg.arguments {
            if let Some(GenericArgument::Type(inner)) = args.args.first() {
                return value_kind(inner);
            }
        }
        return "Custom";
    }
    match seg.ident.to_string().as_str() {
        "String" | "PathBuf" | "char" => "Text",
        "bool" => "Bool",
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128"
        | "isize" => "Int",
        "f32" | "f64" => "Float",
        "Duration" => "Time",
        _ => "Custom",
    }
}

/// The field's doc comment, lines trimmed.
fn doc_of(attrs: &[syn::Attribute]) -> String {
    let lines: Vec<String> = attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|a| match &a.meta {
            syn::Meta::NameValue(nv) => match &nv.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(s), ..
                }) => Some(s.value().trim().to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    lines.join("\n").trim().to_string()
}

#[derive(Default)]
struct EnvAttr {
    name: Option<LitStr>,
    default: Option<Expr>,
    separator: Option<LitStr>,
    aliases: Vec<LitStr>,
}

fn parse_env_attr(input: ParseStream) -> syn::Result<EnvAttr> {
    let mut attr = EnvAttr {
        name: Some(input.parse().map_err(|e| {
            Error::new(
                e.span(),
                "expected the variable name first: `#[env(\"NAME\", default = ..)]`",
            )
        })?),
        ..EnvAttr::default()
    };
    while !input.is_empty() {
        input.parse::<Token![,]>()?;
        if input.is_empty() {
            break;
        }
        let key: syn::Ident = input.parse()?;
        input.parse::<Token![=]>()?;
        if key == "default" {
            if attr.default.is_some() {
                return Err(Error::new(key.span(), "`default` is given twice"));
            }
            attr.default = Some(input.parse()?);
        } else if key == "separator" {
            if attr.separator.is_some() {
                return Err(Error::new(key.span(), "`separator` is given twice"));
            }
            attr.separator = Some(input.parse()?);
        } else if key == "alias" {
            attr.aliases.push(input.parse()?);
        } else {
            return Err(Error::new(
                key.span(),
                "unknown argument: expected `default = ..`, `separator = \"..\"` or `alias = \"..\"`",
            ));
        }
    }
    Ok(attr)
}

fn push_err(errors: &mut Option<Error>, e: Error) {
    match errors {
        Some(all) => all.combine(e),
        None => *errors = Some(e),
    }
}

pub fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(
            input.ident.span(),
            "#[derive(Section)] goes on a struct with named fields",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new(
            input.ident.span(),
            "#[derive(Section)] goes on a struct with named fields",
        ));
    };

    let mut errors: Option<Error> = None;
    let mut section_name = LitStr::new(&input.ident.to_string(), input.ident.span());
    let mut prefix = String::new();
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("section")) {
        let r = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                section_name = meta.value()?.parse()?;
            } else if meta.path.is_ident("prefix") {
                prefix = meta.value()?.parse::<LitStr>()?.value();
            } else {
                return Err(
                    meta.error("unknown argument: expected `name = \"..\"` or `prefix = \"..\"`")
                );
            }
            Ok(())
        });
        if let Err(e) = r {
            push_err(&mut errors, e);
        }
    }

    let mut builds = Vec::new();
    let mut applies = Vec::new();
    let mut checks = Vec::new();
    let mut infos = Vec::new();
    let mut values = Vec::new();
    let cfg = quote!(::sandwich::config);
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        let span = field.span();
        let attrs: Vec<_> = field
            .attrs
            .iter()
            .filter(|a| a.path().is_ident("env"))
            .collect();
        if attrs.len() > 1 {
            push_err(
                &mut errors,
                Error::new(attrs[1].span(), "a field takes one `#[env(..)]`"),
            );
            continue;
        }
        let Some(attr) = attrs.first() else {
            builds.push(quote_spanned!(span=> #ident: ::core::default::Default::default()));
            continue;
        };
        let env = match attr.parse_args_with(parse_env_attr) {
            Ok(e) => e,
            Err(e) => {
                push_err(&mut errors, e);
                continue;
            }
        };
        let name = env.name.expect("parsed first");
        let var = LitStr::new(&format!("{prefix}{}", name.value()), name.span());
        let aliases = &env.aliases;
        let names = quote!(&[#var #(, #aliases)*]);
        let kind = kind(ty);
        if let (Some(sep), Kind::Plain | Kind::Option(_)) = (&env.separator, &kind) {
            push_err(
                &mut errors,
                Error::new(sep.span(), "`separator` is only for `Vec<T>` fields"),
            );
            continue;
        }
        // a string-literal default is parsed like the variable; anything
        // else is an expression of the field's type
        let lit_default = match &env.default {
            Some(Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            })) => Some(s.clone()),
            _ => None,
        };
        let default_text = match (&lit_default, &env.default) {
            (Some(s), _) => Some(s.value()),
            (None, Some(e)) => Some(quote!(#e).to_string()),
            (None, None) => None,
        };
        let sep = env
            .separator
            .clone()
            .unwrap_or_else(|| LitStr::new(",", span));
        let show = |v: TokenStream2| {
            quote!({
                let __v = #v;
                #cfg::EnvValue::to_env(__v).or_else(|| (&&&#cfg::__private::Show(__v)).__sandwich_show())
            })
        };
        let (expr, apply, inner, required, value_kind, value) = match kind {
            Kind::Plain => {
                let fallback = match (&lit_default, &env.default) {
                    (Some(s), _) => quote!(#cfg::parse::<#ty>(__section, #var, #s)?),
                    (None, Some(e)) => quote!(#e),
                    (None, None) => {
                        quote!(return ::core::result::Result::Err(#cfg::missing_any(__section, #names)))
                    }
                };
                let shown = show(quote!(&self.#ident));
                (
                    quote_spanned!(span=> match #cfg::read_any::<#ty>(env, __section, #names)? {
                        ::core::option::Option::Some(v) => v,
                        ::core::option::Option::None => #fallback,
                    }),
                    quote_spanned!(span=>
                        if let ::core::option::Option::Some(v) = #cfg::read_any::<#ty>(env, __section, #names)? {
                            self.#ident = v;
                        }
                    ),
                    ty,
                    env.default.is_none(),
                    value_kind(ty),
                    quote!(#cfg::FieldValue::of::<#ty>(#shown)),
                )
            }
            Kind::Option(inner) => {
                let fallback = match (&lit_default, &env.default) {
                    (Some(s), _) => {
                        quote!(::core::option::Option::Some(#cfg::parse::<#inner>(__section, #var, #s)?))
                    }
                    (None, Some(e)) => quote!(#e),
                    (None, None) => quote!(::core::option::Option::None),
                };
                let shown = show(quote!(__item));
                (
                    quote_spanned!(span=> match #cfg::read_any::<#inner>(env, __section, #names)? {
                        ::core::option::Option::Some(v) => ::core::option::Option::Some(v),
                        ::core::option::Option::None => #fallback,
                    }),
                    quote_spanned!(span=>
                        if let ::core::option::Option::Some(v) = #cfg::read_any::<#inner>(env, __section, #names)? {
                            self.#ident = ::core::option::Option::Some(v);
                        }
                    ),
                    inner,
                    false,
                    value_kind(inner),
                    quote!(#cfg::FieldValue::of::<#inner>(
                        self.#ident.as_ref().and_then(|__item| #shown)
                    )),
                )
            }
            Kind::Vec(inner) => {
                let fallback = match (&lit_default, &env.default) {
                    (Some(s), _) => quote!(#cfg::parse_list::<#inner>(__section, #var, #s, #sep)?),
                    (None, Some(e)) => quote!(#e),
                    (None, None) => quote!(::std::vec::Vec::new()),
                };
                let shown = show(quote!(__item));
                (
                    quote_spanned!(span=> match #cfg::read_list_any::<#inner>(env, __section, #names, #sep)? {
                        ::core::option::Option::Some(v) => v,
                        ::core::option::Option::None => #fallback,
                    }),
                    quote_spanned!(span=>
                        if let ::core::option::Option::Some(v) = #cfg::read_list_any::<#inner>(env, __section, #names, #sep)? {
                            self.#ident = v;
                        }
                    ),
                    inner,
                    false,
                    "List",
                    quote!(#cfg::FieldValue::of::<#inner>({
                        let __items: ::std::vec::Vec<::std::string::String> = self
                            .#ident
                            .iter()
                            .map(|__item| #shown.unwrap_or_default())
                            .collect();
                        if __items.is_empty() {
                            ::core::option::Option::None
                        } else {
                            ::core::option::Option::Some(__items.join(#sep))
                        }
                    })),
                )
            }
        };
        let field_name = LitStr::new(&ident.to_string(), ident.span());
        let kind_ident = syn::Ident::new(value_kind, span);
        let doc = doc_of(&field.attrs);
        let mut info = quote!(
            #cfg::FieldInfo::new(#section_name, #field_name, #var)
                .with_aliases(&[#(#aliases),*])
                .with_required(#required)
                .with_secret(<#inner as #cfg::EnvValue>::SECRET)
                .with_kind(#cfg::ValueKind::#kind_ident)
                .with_doc(#doc)
        );
        if let Some(d) = default_text {
            // a secret's default is a secret too: never in reports
            info = quote!(#info.with_default(
                if <#inner as #cfg::EnvValue>::SECRET { "***" } else { #d }
            ));
        }
        if let Kind::Vec(_) = kind {
            info = quote!(#info.with_separator(#sep));
        }
        infos.push(info);
        checks.push(quote_spanned!(span=>
            if let ::core::result::Result::Err(e) = (|| -> ::core::result::Result<(), ::sandwich::SectionError> {
                let _: #ty = #expr;
                ::core::result::Result::Ok(())
            })() {
                __errors.push(e);
            }
        ));
        values.push(value);
        builds.push(quote_spanned!(span=> #ident: #expr));
        applies.push(apply);
    }
    if let Some(e) = errors {
        return Err(e);
    }

    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::sandwich::FromEnv for #ident #ty_generics #where_clause {
            fn section_name() -> &'static str {
                #section_name
            }

            #[allow(unused_variables)]
            fn from_env(
                env: &::sandwich::Env,
            ) -> ::core::result::Result<Self, ::sandwich::SectionError> {
                let __section = <Self as ::sandwich::FromEnv>::section_name();
                ::core::result::Result::Ok(Self {
                    #( #builds, )*
                })
            }

            #[allow(unused_variables)]
            fn apply_env(
                &mut self,
                env: &::sandwich::Env,
            ) -> ::core::result::Result<(), ::sandwich::SectionError> {
                let __section = <Self as ::sandwich::FromEnv>::section_name();
                #( #applies )*
                ::core::result::Result::Ok(())
            }

            fn fields() -> &'static [#cfg::FieldInfo] {
                const { &[ #( #infos ),* ] }
            }

            #[allow(unused_imports)]
            fn field_values(&self) -> ::std::vec::Vec<#cfg::FieldValue> {
                use #cfg::__private::{ViaDebug as _, ViaDisplay as _, ViaNothing as _};
                ::std::vec![ #( #values ),* ]
            }

            #[allow(unused_variables, unused_mut, clippy::redundant_closure_call)]
            fn check(env: &::sandwich::Env) -> ::std::vec::Vec<::sandwich::SectionError> {
                let __section = <Self as ::sandwich::FromEnv>::section_name();
                let mut __errors = ::std::vec::Vec::new();
                #( #checks )*
                __errors
            }
        }
    })
}
