//go:build kms

package kms

import (
	okkms "gitlab.okg.com/okcoin-commons/ok-kms-go"
)

const Enabled = true

type SDKClient struct{}

func (*SDKClient) init() error {
	return okkms.Init()
}

func (*SDKClient) GetSecretValue(key string) (string, error) {
	return okkms.GetSecretValue(key)
}
