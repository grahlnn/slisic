use super::*;
#[test]
fn slh2_contract_vectors() {
    let packet = Asset::new(Bytes::from_static(&[1, 2, 3]), 0.05);
    assert_eq!(
        hex::encode(packet.frame(0x01020304, 0, false, false)),
        "534c483201020304000000010001000000000003010203"
    );
    assert_eq!(
        hex::encode(&packet.frame(0x01020304, 1, false, true)[..23]),
        "534c483201020304000100010001000300000003010203"
    );
    assert_eq!(
        hex::encode(packet.frame(0x01020304, 0, true, true)),
        "534c483201020304000000010001010100000003010203"
    );
    let mut bytes = vec![0; PAYLOAD + 1];
    bytes[0] = 7;
    bytes[PAYLOAD] = 9;
    let asset = Asset::new(bytes.into(), 0.01);
    assert_eq!(asset.frame(42, 2, false, true)[HEADER], 141 ^ 7); // 7 / 2 XOR 9 / 3
}
#[test]
fn fec_thresholds_and_mtu() {
    assert_eq!(redundancy(100, 0.002), 0);
    assert_eq!(redundancy(100, 0.0021), 12);
    assert_eq!(redundancy(100, 0.05), 16);
    assert_eq!(redundancy(100, 0.4), 28);
    assert_eq!(MAX_DATA + redundancy(MAX_DATA, 1.), 255);
    assert_eq!(HEADER + PAYLOAD, 1100);
}
#[test]
fn parse_viewer_request() {
    let r: Request = serde_json::from_str(
        r#"{"type":"get","epoch":9,"id":5,"track":0,"seg":1,"rate":64,"loss":0.01,"init":true}"#,
    )
    .unwrap();
    assert!(matches!(
        r,
        Request::Get {
            id: 5,
            segment: Segment {
                epoch: 9,
                seg: 1,
                ..
            },
            ..
        }
    ));
}

const LARGE_SHA256: &str = "0e17a4a19edcae8c32558075c8b9795f8231bc3993c80b52ff79a90654ce78fa";

#[test]
fn slh2_large_vector() {
    use sha2::{Digest, Sha256};
    let data = (0..5120).map(|i| i as u8).collect::<Vec<_>>();
    let asset = Asset::new(data.into(), 0.08);
    assert_eq!((asset.data, asset.parity), (5, 2));
    let stream = (0..7)
        .flat_map(|seq| asset.frame(42, seq, false, seq == 6))
        .collect::<Vec<_>>();
    if std::env::var_os("SLH2_EXPORT_VECTOR").is_some() {
        println!("SLH2_VECTOR={}", hex::encode(&stream));
    } else {
        assert_eq!(hex::encode(Sha256::digest(&stream)), LARGE_SHA256);
    }
}
