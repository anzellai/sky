//go:build linux

package rt

// pg_verify_ca_host_test.go — data_tls.go reports sslmode=verify-ca as
// verified TLS and stays silent about it. That is true only when verify-ca
// also checks the host name whenever no root certificate is configured: the
// chain is then checked against the system roots, and anyone can get a
// publicly trusted certificate for a host they control. pgx before v5.14.0
// skipped the host name in that case (GHSA-w722-7wvf-5whx). This test pins the
// check. Linux only: there Go checks the host name before it builds the
// chain, so the error says which check refused the certificate. On macOS the
// platform verifier answers for both checks at once.

import (
	"crypto/x509"
	"encoding/pem"
	"errors"
	"testing"

	"github.com/jackc/pgx/v5"
)

func TestPgVerifyCaWithoutRootChecksTheHostName(t *testing.T) {
	tlsTestEnv(t, false)
	t.Setenv("HOME", t.TempDir()) // no ~/.postgresql/root.crt
	pki := newTestPKI(t)
	block, _ := pem.Decode(pki.certPEM)
	if block == nil {
		t.Fatal("test certificate does not decode")
	}

	// The certificate names localhost. The URL names another host.
	cfg, err := pgx.ParseConfig("postgres://sky@db.example.test:5432/postgres?sslmode=verify-ca")
	if err != nil {
		t.Fatal(err)
	}
	if cfg.TLSConfig == nil || cfg.TLSConfig.VerifyPeerCertificate == nil {
		t.Fatal("verify-ca must verify the server certificate")
	}
	err = cfg.TLSConfig.VerifyPeerCertificate([][]byte{block.Bytes}, nil)
	var host x509.HostnameError
	if !errors.As(err, &host) {
		t.Fatalf("verify-ca with no root certificate must check the host name; got %v", err)
	}
}
