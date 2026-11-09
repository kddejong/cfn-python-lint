fn main() {
    let src = include_str!("/home/kddejong/code/github.com/aws-cloudformation/cfn-lint-v1-worktrees/rust-decode/test/fixtures/templates/bad/core/config_invalid_yaml.yaml");
    match cfn_ast::parser::parse_yaml(src) {
        Ok(_) => println!("parsed"),
        Err(e) => println!("{e}"),
    }
}
