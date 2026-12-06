package objectstore

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	awsconfig "github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/feature/s3/transfermanager"
	"github.com/aws/aws-sdk-go-v2/service/s3"
	"github.com/aws/smithy-go"
)

type S3Config struct {
	Bucket   string
	Prefix   string
	Endpoint string
}

type s3Store struct {
	client   *s3.Client
	uploader *transfermanager.Client
	bucket   string
	prefix   string
}

var bucketName = regexp.MustCompile(`^[a-z0-9][a-z0-9.\-]{1,61}[a-z0-9]$`)

// NewS3 uses the AWS SDK credential chain. With no bucket configured, Forge
// uses its local filesystem and makes no calls to AWS credential providers.
func NewS3(ctx context.Context, settings S3Config) (Store, error) {
	if settings.Bucket == "" {
		if settings.Prefix != "" || settings.Endpoint != "" {
			return nil, errors.New("FORGED_S3_BUCKET is required when configuring shared storage")
		}
		return nil, nil
	}
	if !bucketName.MatchString(settings.Bucket) {
		return nil, errors.New("invalid FORGED_S3_BUCKET")
	}
	if settings.Prefix != "" && !validKey(settings.Prefix) {
		return nil, errors.New("invalid FORGED_S3_PREFIX")
	}
	if settings.Endpoint != "" {
		u, err := url.Parse(settings.Endpoint)
		if err != nil || (u.Scheme != "https" && u.Scheme != "http") || u.Hostname() == "" ||
			u.User != nil || u.RawQuery != "" || u.Fragment != "" {
			return nil, errors.New("FORGED_S3_ENDPOINT must be an HTTP(S) URL without credentials, query, or fragment")
		}
	}
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.ResponseHeaderTimeout = time.Minute
	cfg, err := awsconfig.LoadDefaultConfig(ctx,
		awsconfig.WithHTTPClient(&http.Client{
			Transport:     transport,
			CheckRedirect: func(_ *http.Request, _ []*http.Request) error { return http.ErrUseLastResponse },
		}),
		awsconfig.WithRequestChecksumCalculation(aws.RequestChecksumCalculationWhenRequired),
		awsconfig.WithResponseChecksumValidation(aws.ResponseChecksumValidationWhenRequired),
	)
	if err != nil {
		return nil, fmt.Errorf("load S3 client settings: %w", err)
	}
	if cfg.Region == "" {
		if settings.Endpoint == "" {
			return nil, errors.New("set AWS_REGION for shared S3 storage")
		}
		cfg.Region = "us-east-1"
	}
	client := s3.NewFromConfig(cfg, func(opts *s3.Options) {
		if settings.Endpoint != "" {
			opts.BaseEndpoint = aws.String(settings.Endpoint)
			opts.UsePathStyle = true
		}
	})
	uploader := transfermanager.New(client, func(opts *transfermanager.Options) {
		opts.Concurrency = 2
		opts.PartSizeBytes = 16 << 20
		opts.MultipartUploadThreshold = 64 << 20
		opts.FailTimeout = 20 * time.Second
		opts.RequestChecksumCalculation = aws.RequestChecksumCalculationWhenRequired
	})
	return &s3Store{client: client, uploader: uploader, bucket: settings.Bucket, prefix: settings.Prefix}, nil
}

func (s *s3Store) objectKey(key string) (*string, error) {
	if !validKey(key) {
		return nil, errors.New("invalid S3 object key")
	}
	if s.prefix != "" {
		key = s.prefix + "/" + key
	}
	return aws.String(key), nil
}

func (s *s3Store) Put(ctx context.Context, key string, src io.ReadSeeker, size int64) error {
	objectKey, err := s.objectKey(key)
	if err != nil {
		return err
	}
	_, err = s.uploader.UploadObject(ctx, &transfermanager.UploadObjectInput{
		Bucket: aws.String(s.bucket), Key: objectKey, Body: src, ContentLength: aws.Int64(size),
	})
	return err
}

func (s *s3Store) Open(ctx context.Context, key string) (io.ReadCloser, int64, error) {
	objectKey, err := s.objectKey(key)
	if err != nil {
		return nil, 0, err
	}
	out, err := s.client.GetObject(ctx, &s3.GetObjectInput{Bucket: aws.String(s.bucket), Key: objectKey})
	if err != nil {
		var apiErr smithy.APIError
		if errors.As(err, &apiErr) && (apiErr.ErrorCode() == "NoSuchKey" || apiErr.ErrorCode() == "NotFound") {
			return nil, 0, os.ErrNotExist
		}
		return nil, 0, err
	}
	if out.ContentLength == nil || *out.ContentLength < 0 {
		_ = out.Body.Close()
		return nil, 0, errors.New("S3 response has no valid content length")
	}
	return out.Body, *out.ContentLength, nil
}

func (s *s3Store) Delete(ctx context.Context, key string) error {
	objectKey, err := s.objectKey(key)
	if err != nil {
		return err
	}
	_, err = s.client.DeleteObject(ctx, &s3.DeleteObjectInput{Bucket: aws.String(s.bucket), Key: objectKey})
	return err
}
