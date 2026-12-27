# A certificate for tests only

`tests/mqtt_tls.rs` puts a TLS stack in front of the MQTT server with this
certificate and its key. The key is public, here in the repository: nothing
but that test may trust it or use it. It names `mqtt.test`, a host that does
not exist, and is its own issuer. It is valid until 2126, so that no test
fails for the date. `.gitleaks.toml` lets the secret scan pass this one key.

It was made with OpenSSL 4.1:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -sha256 \
  -subj "/CN=RustNative TEST ONLY" \
  -not_before 20260101000000Z -not_after 21260101000000Z \
  -addext "basicConstraints=critical,CA:FALSE" \
  -addext "subjectAltName=DNS:mqtt.test" -addext "extendedKeyUsage=serverAuth" \
  -keyout test-only-key.pem -out test-only-certificate.pem
```
