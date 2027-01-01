package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os/exec"
	"strconv"
	"strings"
	"time"
)

// CLI は 1 回ごとに 0.5 秒ほど CPU を使うので、同時に動かす数を絞る（このサーバーでは、ほかのものも動いている）。
var slots = make(chan struct{}, 4)

// aws は AWS CLI を 1 回動かし、JSON の結果を out に入れる。
func aws(ctx context.Context, out any, args ...string) error {
	slots <- struct{}{}
	defer func() { <-slots }()
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, env("AWS_CLI", "aws"), append(args, "--output", "json", "--no-cli-pager")...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	name := strings.Join(args[:min(2, len(args))], " ")
	if err := cmd.Run(); err != nil {
		text := strings.TrimSpace(stderr.String())
		if ctx.Err() != nil {
			text = "時間切れ"
		} else if text == "" {
			text = err.Error()
		}
		return fmt.Errorf("aws %s：%s", name, text)
	}
	if stdout.Len() == 0 { // 結果が空のとき、CLI は何も出さないことがある
		return nil
	}
	if err := json.Unmarshal(stdout.Bytes(), out); err != nil {
		return errors.New("aws " + name + "：結果を読めません（" + err.Error() + "）")
	}
	return nil
}

// row は DynamoDB の 1 行（CLI の {"S": …}・{"N": …} の形）。
type row map[string]struct {
	S string `json:"S"`
	N string `json:"N"`
}

func (r row) num(name string) int64 {
	f, _ := strconv.ParseFloat(r[name].N, 64)
	return int64(f)
}
