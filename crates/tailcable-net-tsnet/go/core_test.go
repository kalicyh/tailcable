package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"io"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"testing"
	"time"

	"tailscale.com/client/tailscale/apitype"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
	"tailscale.com/types/views"
)

func TestNewAndCloseLifecycle(t *testing.T) {
	dir := t.TempDir()
	h, err := newServer("test-node", dir, "", "https://hs.example.com", true)
	if err != nil {
		t.Fatalf("newServer failed: %v", err)
	}
	if h <= 0 {
		t.Fatalf("expected positive handle, got %d", h)
	}

	// Status before Start returns NoState JSON cleanly.
	raw, err := statusJSON(h)
	if err != nil {
		t.Fatalf("statusJSON before start failed: %v", err)
	}
	if !bytes.Contains([]byte(raw), []byte(`"NoState"`)) {
		t.Fatalf("expected NoState in status JSON, got: %s", raw)
	}

	if err := closeServerHandle(h); err != nil {
		t.Fatalf("closeServerHandle failed: %v", err)
	}
	// Closing twice must return an error without panicking.
	if err := closeServerHandle(h); err == nil {
		t.Fatalf("expected error on second close")
	}
}

func TestNewServerValidation(t *testing.T) {
	if _, err := newServer("", t.TempDir(), "", "", false); err == nil {
		t.Fatalf("expected error for empty hostname")
	}
	badPath := filepath.Join(t.TempDir(), "not-a-dir")
	if err := os.WriteFile(badPath, []byte("not a dir"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := newServer("node", badPath, "", "", false); err == nil {
		t.Fatalf("expected error when state_dir is a regular file")
	}
	if err := closeListenerHandle(999999); err == nil {
		t.Fatalf("expected error closing unknown listener handle")
	}
}

func TestValidateLoopbackAddr(t *testing.T) {
	if _, err := validateLoopbackAddr("127.0.0.1:12345"); err != nil {
		t.Fatalf("expected loopback IPv4 to pass: %v", err)
	}
	if _, err := validateLoopbackAddr("[::1]:12345"); err != nil {
		t.Fatalf("expected loopback IPv6 to pass: %v", err)
	}
	if _, err := validateLoopbackAddr("192.168.1.5:12345"); err == nil {
		t.Fatalf("expected non-loopback address to be rejected")
	}
	if _, err := validateLoopbackAddr("127.0.0.1:0"); err == nil {
		t.Fatalf("expected port 0 to be rejected")
	}
}

func TestOneShotDialBridgeAuthAndRelay(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	peerEnd, bridgeEnd := net.Pipe()
	defer peerEnd.Close()

	localAddr, secretHex, err := startOneShotDialBridge(ctx, bridgeEnd, 5*time.Second)
	if err != nil {
		t.Fatalf("startOneShotDialBridge failed: %v", err)
	}
	secret, err := hex.DecodeString(secretHex)
	if err != nil || len(secret) != bridgeSecretLen {
		t.Fatalf("invalid secret hex: len=%d err=%v", len(secret), err)
	}

	// 1. Rogue local client with wrong secret must be rejected and MUST NOT consume the one-shot listener.
	rogue, err := net.Dial("tcp", localAddr)
	if err != nil {
		t.Fatalf("rogue dial failed: %v", err)
	}
	badSecret := make([]byte, bridgeSecretLen)
	_, _ = rogue.Write(badSecret)
	oneByte := make([]byte, 1)
	_ = rogue.SetReadDeadline(time.Now().Add(time.Second))
	if _, rErr := rogue.Read(oneByte); rErr == nil {
		t.Fatalf("expected rogue connection to be closed")
	}
	_ = rogue.Close()

	// 2. Legitimate client with valid secret gets ACK and full bidirectional relay.
	client, err := net.Dial("tcp", localAddr)
	if err != nil {
		t.Fatalf("legit dial failed: %v", err)
	}
	defer client.Close()

	if err := writeFull(client, secret); err != nil {
		t.Fatalf("write secret failed: %v", err)
	}
	var ack [1]byte
	if _, err := io.ReadFull(client, ack[:]); err != nil {
		t.Fatalf("read ack failed: %v", err)
	}
	if ack[0] != bridgeDialAckByte {
		t.Fatalf("expected ack 0x%02x, got 0x%02x", bridgeDialAckByte, ack[0])
	}

	// Bidirectional data transfer test.
	errCh := make(chan error, 1)
	go func() {
		buf := make([]byte, 5)
		if _, err := io.ReadFull(peerEnd, buf); err != nil {
			errCh <- err
			return
		}
		if string(buf) != "hello" {
			errCh <- io.ErrUnexpectedEOF
			return
		}
		_, err := peerEnd.Write([]byte("world"))
		errCh <- err
	}()

	if _, err := client.Write([]byte("hello")); err != nil {
		t.Fatalf("client write failed: %v", err)
	}
	reply := make([]byte, 5)
	if _, err := io.ReadFull(client, reply); err != nil {
		t.Fatalf("client read failed: %v", err)
	}
	if string(reply) != "world" {
		t.Fatalf("expected world, got %q", string(reply))
	}
	if err := <-errCh; err != nil {
		t.Fatalf("peer side failed: %v", err)
	}
}

func TestListenForwardPreludeAndRelay(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	// Simulate Rust's local loopback listener.
	rustLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer rustLn.Close()

	var secret [bridgeSecretLen]byte
	for i := range secret {
		secret[i] = byte(i + 1)
	}

	// Fake incoming tsnet connection with a specific Tailnet RemoteAddr.
	peerEnd, tsSide := net.Pipe()
	defer peerEnd.Close()
	wrappedTsConn := &fakeAddrConn{
		Conn:       tsSide,
		remoteAddr: &net.TCPAddr{IP: net.ParseIP("100.64.0.42"), Port: 54321},
	}

	go forwardAcceptedToLoopback(ctx, wrappedTsConn, rustLn.Addr().String(), secret)

	accepted, err := rustLn.Accept()
	if err != nil {
		t.Fatalf("rust accept failed: %v", err)
	}
	defer accepted.Close()

	// Read and verify secret + remoteAddr header.
	var gotSecret [bridgeSecretLen]byte
	if _, err := io.ReadFull(accepted, gotSecret[:]); err != nil {
		t.Fatalf("read secret failed: %v", err)
	}
	if !bytes.Equal(gotSecret[:], secret[:]) {
		t.Fatalf("secret mismatch")
	}
	var lenBuf [2]byte
	if _, err := io.ReadFull(accepted, lenBuf[:]); err != nil {
		t.Fatalf("read addr len failed: %v", err)
	}
	addrLen := binary.BigEndian.Uint16(lenBuf[:])
	addrBuf := make([]byte, addrLen)
	if _, err := io.ReadFull(accepted, addrBuf); err != nil {
		t.Fatalf("read addr failed: %v", err)
	}
	if string(addrBuf) != "100.64.0.42:54321" {
		t.Fatalf("expected 100.64.0.42:54321, got %q", string(addrBuf))
	}

	// Verify raw payload flows cleanly after prelude.
	go func() {
		_, _ = peerEnd.Write([]byte("ping!"))
	}()
	payload := make([]byte, 5)
	if _, err := io.ReadFull(accepted, payload); err != nil {
		t.Fatalf("read payload failed: %v", err)
	}
	if string(payload) != "ping!" {
		t.Fatalf("expected ping!, got %q", string(payload))
	}
}

func TestDTOBuilders(t *testing.T) {
	directPing := buildPingDTO(&ipnstate.PingResult{
		IP:             "100.64.0.2",
		NodeIP:         "100.64.0.2",
		NodeName:       "lab-host-a",
		LatencySeconds: 0.0125,
		Endpoint:       "203.0.113.5:41641",
	})
	if !directPing.IsDirect || directPing.LatencyMs != 12.5 {
		t.Fatalf("unexpected direct ping DTO: %+v", directPing)
	}

	derpPing := buildPingDTO(&ipnstate.PingResult{
		IP:             "100.64.0.3",
		LatencySeconds: 0.045,
		DERPRegionID:   12,
		DERPRegionCode: "hkg",
	})
	if derpPing.IsDirect || derpPing.DERPRegionCode != "hkg" {
		t.Fatalf("unexpected derp ping DTO: %+v", derpPing)
	}

	who := buildWhoIsDTO(&apitype.WhoIsResponse{
		Node: &tailcfg.Node{
			StableID:     "n12345",
			Name:         "flasher.tailnet.ts.net.",
			ComputedName: "flasher",
			Tags:         []string{"tag:lab"},
			Addresses:    []netip.Prefix{netip.MustParsePrefix("100.64.0.9/32")},
		},
		UserProfile: &tailcfg.UserProfile{
			LoginName:   "dev@example.com",
			DisplayName: "Dev User",
		},
	}, "100.64.0.9:50000")
	if who.NodeID != "n12345" || who.HostName != "flasher" || who.LoginName != "dev@example.com" || who.IP != "100.64.0.9" || len(who.Tags) != 1 {
		t.Fatalf("unexpected whois DTO: %+v", who)
	}

	tags := views.SliceOf([]string{"tag:host"})
	st := buildStatusDTO(&ipnstate.Status{
		BackendState: "Running",
		TailscaleIPs: []netip.Addr{netip.MustParseAddr("100.64.0.1")},
		Self: &ipnstate.PeerStatus{
			ID:           "self1",
			HostName:     "host-a",
			DNSName:      "host-a.ts.net.",
			TailscaleIPs: []netip.Addr{netip.MustParseAddr("100.64.0.1")},
			Tags:         &tags,
			Online:       true,
		},
	})
	if st.BackendState != "Running" || st.Self == nil || len(st.Self.Tags) != 1 || st.Self.Tags[0] != "tag:host" {
		t.Fatalf("unexpected status DTO: %+v", st)
	}
}

type fakeAddrConn struct {
	net.Conn
	remoteAddr net.Addr
}

func (f *fakeAddrConn) RemoteAddr() net.Addr {
	return f.remoteAddr
}
