#[test]
fn a_claim_compiles() {
    leader_tls::install_pool_probe(|| true);
    assert_eq!(gravity_deps::catalog_free(|| 7), 7);
}
