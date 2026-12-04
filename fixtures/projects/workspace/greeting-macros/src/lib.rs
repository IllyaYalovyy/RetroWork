use proc_macro::{Literal, TokenStream, TokenTree};

/// Expands to the name used by the integration test.
#[proc_macro]
pub fn test_name(_input: TokenStream) -> TokenStream {
    TokenTree::Literal(Literal::string("RetroWork")).into()
}
