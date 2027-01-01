// API Gateway（REST API）の TOKEN 認可（hdt-auth）。端末のトークンを確かめる。
// 結果は API Gateway が 5 分キャッシュするので、毎回は呼ばれない。
package main

import (
	"context"
	"crypto/subtle"
	"strings"

	"github.com/aws/aws-lambda-go/events"
	"github.com/aws/aws-lambda-go/lambda"

	"hdt-lambda/internal/db"
)

func authorize(secret string) func(context.Context, events.APIGatewayCustomAuthorizerRequest) (events.APIGatewayCustomAuthorizerResponse, error) {
	return func(_ context.Context, e events.APIGatewayCustomAuthorizerRequest) (events.APIGatewayCustomAuthorizerResponse, error) {
		effect := "Deny"
		if subtle.ConstantTimeCompare([]byte(e.AuthorizationToken), []byte(secret)) == 1 {
			effect = "Allow"
		}
		api, _, _ := strings.Cut(e.MethodArn, "/") // キャッシュが他のパスでも使えるように、API 全体を対象にする
		return events.APIGatewayCustomAuthorizerResponse{PrincipalID: "device", PolicyDocument: events.APIGatewayCustomAuthorizerPolicy{
			Version: "2012-10-17", Statement: []events.IAMPolicyStatement{
				{Action: []string{"execute-api:Invoke"}, Effect: effect, Resource: []string{api + "/*"}}}}}, nil
	}
}

func main() { lambda.Start(authorize(db.Must("DEVICE_TOKEN"))) }
