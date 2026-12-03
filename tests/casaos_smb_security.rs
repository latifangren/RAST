use rast::{
    casaos_store::{self, yaml},
    host_storage::{protocol::SmbShareSpec, smb},
};

#[test]
fn casaos_feed_validation_rejects_private_address_ranges() {
    for url in [
        "http://10.20.30.40/catalog.zip",
        "http://172.16.0.1/catalog.zip",
        "http://172.31.255.254/catalog.zip",
        "http://192.168.1.2/catalog.zip",
        "http://[fc00::1]/catalog.zip",
        "http://[fd12::1]/catalog.zip",
        "http://[::ffff:192.168.1.2]/catalog.zip",
    ] {
        assert!(casaos_store::validate_store_url(url).is_err(), "{url}");
    }
    assert!(casaos_store::validate_store_url("https://casaos.app/store/main.zip").is_ok());
}

#[test]
fn casaos_yaml_alias_expansion_is_bounded() {
    let mut yaml_text =
        String::from("x0: &x0 [value, value, value, value, value, value, value, value]\n");
    for level in 1..=8 {
        yaml_text.push_str(&format!("x{level}: &x{level} ["));
        for index in 0..8 {
            if index != 0 {
                yaml_text.push_str(", ");
            }
            yaml_text.push_str(&format!("*x{}", level - 1));
        }
        yaml_text.push_str("]\n");
    }
    assert!(yaml::parse_yaml(&yaml_text)
        .unwrap_err()
        .contains("expansion exceeds"));
}

#[test]
fn smb_share_validation_and_rendering_stay_restricted() {
    let share = SmbShareSpec {
        share_name: "Media".into(),
        path: "/srv/media".into(),
        comment: "Films".into(),
        read_only: true,
        guest_ok: false,
        browseable: true,
        valid_users: vec!["alice".into()],
    };
    let validated = smb::validate_share_spec(&share).unwrap();
    let rendered = smb::render_smb_rast_conf(&[validated]).unwrap();
    assert!(rendered.contains("[Media]"));
    assert!(rendered.contains("read only = yes"));
    assert!(!rendered.contains("force user = root"));
    assert!(smb::validate_smb_share_path("/etc").is_err());
    assert!(smb::validate_smb_share_path("/mnt").is_err());
}
