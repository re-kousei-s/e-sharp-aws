FROM golang:1.27.5-alpine AS build
WORKDIR /src
COPY go.mod *.go monitor.html cost.html diagram.svg ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags "-s -w" -o /hdt-monitor .

FROM amazon/aws-cli:latest
COPY --from=build /hdt-monitor /usr/local/bin/hdt-monitor
USER 1000
ENTRYPOINT ["hdt-monitor"]
