//! Built against the released graph crate during the store-format compatibility check.
#[cfg(feature = "store")]
fn main() {
    use semwright_project_graph::{
        GraphError, GraphStore, ProjectId, composition::PrincipalBinding,
    };
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let directory = PathBuf::from(args.next().unwrap());
    let expected = args.next().unwrap().into_string().unwrap();
    let project = ProjectId::parse("prj_11111111111111111111111111111111".into()).unwrap();
    let result = GraphStore::open(
        &directory,
        project,
        PrincipalBinding::Named("compatibility-fixture-owner".into()),
        false,
    );
    match (expected.as_str(), result) {
        ("open-v1", Ok(_)) => println!("Released reader opened the v1 control"),
        (
            "reject-v2",
            Err(GraphError::Invalid("unsupported store version; no destructive migration")),
        ) => {
            println!("Released reader rejected the v2 store version")
        }
        (_, Ok(_)) => panic!("Released reader unexpectedly opened the store"),
        (_, Err(error)) => panic!("Released reader returned an unexpected error: {error:?}"),
    }
}

#[cfg(not(feature = "store"))]
fn main() {
    eprintln!("This fixture requires the store feature");
    std::process::exit(2);
}
