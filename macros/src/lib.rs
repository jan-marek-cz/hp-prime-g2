//! `#[hp_prime_g2::main]`, see the documentation of the `hp-prime-g2` crate.

use proc_macro::TokenStream;
use quote::quote;
use syn::{ItemFn, parse_macro_input, spanned::Spanned};

/// Marks the function that starts the program:
///
/// ```ignore
/// #[hp_prime_g2::main]
/// async fn main(spawner: Spawner, board: Board) {}
/// ```
///
/// It runs as an Embassy task once the screen is on. The function may return:
/// the other tasks keep running, and so does the screen.
#[proc_macro_attribute]
pub fn main(args: TokenStream, item: TokenStream) -> TokenStream {
    let function = parse_macro_input!(item as ItemFn);
    let mut errors = Vec::new();
    if !args.is_empty() {
        errors.push(syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[hp_prime_g2::main] takes no arguments",
        ));
    }
    if function.sig.asyncness.is_none() {
        errors.push(syn::Error::new(
            function.sig.fn_token.span(),
            "the main function must be `async`",
        ));
    }
    if function.sig.inputs.len() != 2 {
        errors.push(syn::Error::new(
            function.sig.inputs.span(),
            "the main function takes two arguments: `(spawner: Spawner, board: Board)`",
        ));
    }
    if let Some(error) = errors.into_iter().reduce(|mut all, error| {
        all.combine(error);
        all
    }) {
        return error.to_compile_error().into();
    }

    let name = &function.sig.ident;
    quote! {
        #[::embassy_executor::task]
        #function

        // Called by `hp_prime_g2` once the hardware is ready.
        #[doc(hidden)]
        #[unsafe(no_mangle)]
        fn __hp_prime_g2_main(spawner: ::hp_prime_g2::Spawner, board: ::hp_prime_g2::Board) {
            spawner.spawn(#name(spawner, board).unwrap());
        }
    }
    .into()
}
