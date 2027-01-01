// Package db は、DynamoDB の表（1 つ）の読み書きを短く書くための道具。
package db

import (
	"context"
	"os"
	"strconv"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"
)

// Item は表の 1 行。
type Item = map[string]types.AttributeValue

// Table は DynamoDB の表。
type Table struct {
	*dynamodb.Client
	Name *string
}

// New は環境変数 TABLE（無ければ hdt）の表を返す。
func New(cfg aws.Config) Table {
	return Table{dynamodb.NewFromConfig(cfg), aws.String(Env("TABLE", "hdt"))}
}

// Env は環境変数を読む。空なら fallback。
func Env(key, fallback string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return fallback
}

// EnvInt は整数の環境変数を読む。数字でなければ、起動に失敗させる（間違った設定で動き続けないように）。
func EnvInt(key string, fallback int) int {
	v := os.Getenv(key)
	if v == "" {
		return fallback
	}
	n, err := strconv.Atoi(v)
	if err != nil {
		panic(key + " は整数で設定してください: " + v)
	}
	return n
}

// Must は必須の環境変数を読む。
func Must(key string) string {
	v := os.Getenv(key)
	if v == "" {
		panic("環境変数 " + key + " がありません")
	}
	return v
}

func S(v string) types.AttributeValue { return &types.AttributeValueMemberS{Value: v} }
func N(v int64) types.AttributeValue {
	return &types.AttributeValueMemberN{Value: strconv.FormatInt(v, 10)}
}
func Key(pk, sk string) Item { return Item{"pk": S(pk), "sk": S(sk)} }

// Str は文字列の項目を読む。無ければ空。
func Str(item Item, name string) string {
	if v, ok := item[name].(*types.AttributeValueMemberS); ok {
		return v.Value
	}
	return ""
}

// Float は数の項目を読む。無ければ 0。
func Float(item Item, name string) float64 {
	if v, ok := item[name].(*types.AttributeValueMemberN); ok {
		f, _ := strconv.ParseFloat(v.Value, 64)
		return f
	}
	return 0
}

// Int は整数の項目を読む。無ければ 0。
func Int(item Item, name string) int64 {
	if v, ok := item[name].(*types.AttributeValueMemberN); ok {
		if n, err := strconv.ParseInt(v.Value, 10, 64); err == nil {
			return n
		}
	}
	return int64(Float(item, name))
}

// Get は 1 行を読む（最新の値）。無ければ nil。fields を渡すと、その項目だけ。
func (t Table) Get(ctx context.Context, pk, sk, fields string) (Item, error) {
	in := &dynamodb.GetItemInput{TableName: t.Name, Key: Key(pk, sk), ConsistentRead: aws.Bool(true)}
	if fields != "" {
		in.ProjectionExpression = &fields
	}
	out, err := t.GetItem(ctx, in)
	if err != nil {
		return nil, err
	}
	return out.Item, nil
}

// All は pk が同じ行を全部読む（最新の値）。prefix を渡すと、sk がそれで始まる行だけ。
func (t Table) All(ctx context.Context, pk, prefix string) ([]Item, error) {
	in := &dynamodb.QueryInput{TableName: t.Name, KeyConditionExpression: aws.String("pk = :p"),
		ExpressionAttributeValues: Item{":p": S(pk)}, ConsistentRead: aws.Bool(true)}
	if prefix != "" {
		in.KeyConditionExpression = aws.String("pk = :p AND begins_with(sk, :x)")
		in.ExpressionAttributeValues[":x"] = S(prefix)
	}
	var items []Item
	for pages := dynamodb.NewQueryPaginator(t.Client, in); pages.HasMorePages(); {
		page, err := pages.NextPage(ctx)
		if err != nil {
			return nil, err
		}
		items = append(items, page.Items...)
	}
	return items, nil
}

// Delete は 1 行を消す。
func (t Table) Delete(ctx context.Context, pk, sk string) error {
	_, err := t.DeleteItem(ctx, &dynamodb.DeleteItemInput{TableName: t.Name, Key: Key(pk, sk)})
	return err
}
