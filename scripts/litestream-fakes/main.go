// Command litestream-fakes runs an in-process S3 or SFTP server on 127.0.0.1
// so scripts/litestream-ha-test.sh can verify Litestream replication without
// Docker. It is a test fixture only — never point production at it.
//
//	litestream-fakes s3   -addr 127.0.0.1:9100 -bucket forged-backup
//	litestream-fakes sftp -addr 127.0.0.1:2022 -user backup -password secret \
//	                      -authorized-key ~/.ssh/id_ed25519.pub -host-key-out hk.pub
//
// Both modes print "READY <addr>" on stdout once listening and run until
// SIGINT/SIGTERM.
package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"syscall"

	"github.com/johannesboyne/gofakes3"
	"github.com/johannesboyne/gofakes3/backend/s3mem"
	"github.com/pkg/sftp"
	"golang.org/x/crypto/ssh"
)

func main() {
	if len(os.Args) < 2 {
		log.Fatal("usage: litestream-fakes (s3|sftp) [flags]")
	}
	var err error
	switch os.Args[1] {
	case "s3":
		err = runS3(os.Args[2:])
	case "sftp":
		err = runSFTP(os.Args[2:])
	default:
		err = fmt.Errorf("unknown mode %q", os.Args[1])
	}
	if err != nil {
		log.Fatal(err)
	}
}

func waitForSignal() {
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, syscall.SIGINT, syscall.SIGTERM)
	<-ch
}

func runS3(args []string) error {
	fs := flag.NewFlagSet("s3", flag.ExitOnError)
	addr := fs.String("addr", "127.0.0.1:9100", "listen address")
	bucket := fs.String("bucket", "forged-backup", "bucket to pre-create")
	_ = fs.Parse(args)

	backend := s3mem.New()
	if err := backend.CreateBucket(*bucket); err != nil {
		return fmt.Errorf("create bucket: %w", err)
	}
	faker := gofakes3.New(backend, gofakes3.WithAutoBucket(false))
	ln, err := net.Listen("tcp", *addr)
	if err != nil {
		return err
	}
	srv := &http.Server{Handler: faker.Server()}
	go func() {
		if err := srv.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatal(err)
		}
	}()
	fmt.Printf("READY %s\n", ln.Addr())
	waitForSignal()
	return srv.Close()
}

func runSFTP(args []string) error {
	fs := flag.NewFlagSet("sftp", flag.ExitOnError)
	addr := fs.String("addr", "127.0.0.1:2022", "listen address")
	user := fs.String("user", "backup", "accepted username")
	password := fs.String("password", "", "accepted password (empty = password auth disabled)")
	authKey := fs.String("authorized-key", "", "path to an authorized_keys-format public key (optional)")
	hostKeyOut := fs.String("host-key-out", "", "write the server host public key (authorized_keys format) here")
	_ = fs.Parse(args)

	_, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		return err
	}
	signer, err := ssh.NewSignerFromKey(priv)
	if err != nil {
		return err
	}
	if *hostKeyOut != "" {
		if err := os.WriteFile(*hostKeyOut, ssh.MarshalAuthorizedKey(signer.PublicKey()), 0o644); err != nil {
			return err
		}
	}

	var allowedKey ssh.PublicKey
	if *authKey != "" {
		buf, err := os.ReadFile(*authKey)
		if err != nil {
			return err
		}
		if allowedKey, _, _, _, err = ssh.ParseAuthorizedKey(buf); err != nil {
			return fmt.Errorf("parse authorized key: %w", err)
		}
	}

	cfg := &ssh.ServerConfig{}
	if *password != "" {
		cfg.PasswordCallback = func(c ssh.ConnMetadata, pw []byte) (*ssh.Permissions, error) {
			if c.User() == *user && string(pw) == *password {
				return nil, nil
			}
			return nil, errors.New("bad credentials")
		}
	}
	if allowedKey != nil {
		cfg.PublicKeyCallback = func(c ssh.ConnMetadata, k ssh.PublicKey) (*ssh.Permissions, error) {
			if c.User() == *user && string(k.Marshal()) == string(allowedKey.Marshal()) {
				return nil, nil
			}
			return nil, errors.New("unknown key")
		}
	}
	cfg.AddHostKey(signer)

	ln, err := net.Listen("tcp", *addr)
	if err != nil {
		return err
	}
	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			go serveSSHConn(conn, cfg)
		}
	}()
	fmt.Printf("READY %s\n", ln.Addr())
	waitForSignal()
	return ln.Close()
}

func serveSSHConn(conn net.Conn, cfg *ssh.ServerConfig) {
	_, chans, reqs, err := ssh.NewServerConn(conn, cfg)
	if err != nil {
		log.Printf("ssh handshake: %v", err)
		return
	}
	go ssh.DiscardRequests(reqs)
	for nc := range chans {
		if nc.ChannelType() != "session" {
			_ = nc.Reject(ssh.UnknownChannelType, "session only")
			continue
		}
		ch, chReqs, err := nc.Accept()
		if err != nil {
			continue
		}
		go func() {
			for req := range chReqs {
				ok := req.Type == "subsystem" && len(req.Payload) > 4 && string(req.Payload[4:]) == "sftp"
				_ = req.Reply(ok, nil)
				if !ok {
					continue
				}
				srv, err := sftp.NewServer(ch)
				if err != nil {
					log.Printf("sftp server: %v", err)
					_ = ch.Close()
					return
				}
				if err := srv.Serve(); err != nil && !errors.Is(err, io.EOF) {
					log.Printf("sftp serve: %v", err)
				}
				_ = srv.Close()
				return
			}
		}()
	}
}
