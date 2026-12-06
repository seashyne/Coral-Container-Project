use super::*;
use tempfile::NamedTempFile;

#[test]
fn default_rootless_spec_is_valid_and_roundtrips() {
    let spec = OciSpec::default_spec(true, 1000, 1000);
    spec.validate().expect("default rootless spec must be valid");
    assert!(spec.has_namespace(LinuxNamespaceType::User));
    assert!(spec.has_namespace(LinuxNamespaceType::Pid));

    let tmp = NamedTempFile::new().unwrap();
    spec.to_file(tmp.path()).unwrap();
    let loaded = OciSpec::from_file(tmp.path()).unwrap();
    assert_eq!(spec, loaded);
}

#[test]
fn default_spec_sets_no_resource_limits() {
    // Docker's behaviour: no `-m`/`--cpus`/`--pids-limit` means no cgroup limit at all.
    let spec = OciSpec::default_spec(true, 1000, 1000);
    let linux = spec.linux.as_ref().expect("linux section");
    assert!(
        linux.resources.is_none(),
        "a default spec must not cap memory/cpu/pids"
    );

    // The key is omitted entirely, so nothing downstream can mistake 128 MiB for intent.
    let json = serde_json::to_string(&spec).unwrap();
    assert!(!json.contains("\"resources\""), "unexpected resources in {json}");
}

#[test]
fn explicit_limits_survive_a_roundtrip() {
    let mut spec = OciSpec::default_spec(true, 1000, 1000);
    spec.linux.as_mut().unwrap().resources = Some(LinuxResources {
        memory: Some(LinuxMemory {
            limit: Some(4 * 1024 * 1024 * 1024),
            reservation: None,
            swap: None,
        }),
        cpu: Some(LinuxCpu {
            shares: Some(1024),
            quota: Some(200_000),
            period: Some(100_000),
        }),
        pids: Some(LinuxPids { limit: 4096 }),
    });
    spec.validate().expect("explicit limits must validate");

    let tmp = NamedTempFile::new().unwrap();
    spec.to_file(tmp.path()).unwrap();
    let loaded = OciSpec::from_file(tmp.path()).unwrap();
    let res = loaded.linux.unwrap().resources.unwrap();
    assert_eq!(res.memory.unwrap().limit, Some(4 * 1024 * 1024 * 1024));
    assert_eq!(res.pids.unwrap().limit, 4096);
}

#[test]
fn rejects_relative_cwd_and_empty_args() {
    let mut spec = OciSpec::default_spec(false, 0, 0);
    spec.process.as_mut().unwrap().cwd = "relative/path".into();
    assert!(matches!(spec.validate(), Err(OciError::Validation(_))));

    let mut spec2 = OciSpec::default_spec(false, 0, 0);
    spec2.process.as_mut().unwrap().args.clear();
    assert!(matches!(spec2.validate(), Err(OciError::Validation(_))));
}
