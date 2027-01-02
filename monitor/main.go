// AWS の監視ツール。このサーバーで動かし、AWS CLI でいまの様子を読んで、構成図の上に重ねて見せる。見るだけで、何も変えない。
//
//	docker compose up -d --build  →  http://localhost:18100
//
// 画面を開いている間だけ AWS に聞きに行く（誰も見ていなければ、CLI は動かない）。
//
//	GET /        … 画面（monitor.html に、構成図 diagram.svg を埋め込む）
//	GET /data    … いまの様子（JSON）。集めるのは collect.go
//	GET /cost    … 費用の試算（cost.html。AWS には聞きに行かない）
//
// 構成図は ../architecture-live.drawio が元。直したら ./diagram.sh で diagram.svg を作り直す。
package main

import (
	_ "embed"
	"encoding/json"
	"log"
	"net/http"
	"os"
	"strings"
	"time"
)

//go:embed monitor.html
var page string

//go:embed cost.html
var cost []byte

//go:embed diagram.svg
var diagram string

func env(key, fallback string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return fallback
}

func main() {
	c := newCollector()
	html := []byte(strings.Replace(page, "<!--DIAGRAM-->", diagram, 1))
	mux := http.NewServeMux()
	mux.HandleFunc("GET /{$}", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		_, _ = w.Write(html)
	})
	mux.HandleFunc("GET /cost", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		_, _ = w.Write(cost)
	})
	mux.HandleFunc("GET /data", func(w http.ResponseWriter, _ *http.Request) {
		c.watched()
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Cache-Control", "no-store")
		_ = json.NewEncoder(w).Encode(c.snapshot())
	})
	srv := &http.Server{Addr: env("LISTEN", "127.0.0.1:18100"), Handler: mux, ReadHeaderTimeout: 5 * time.Second}
	log.Println("http://" + srv.Addr)
	log.Fatal(srv.ListenAndServe())
}
