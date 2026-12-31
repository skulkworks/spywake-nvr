# Development only: the far end of a line for grid-start.bench.ts.
FROM python:3.12-alpine
RUN apk add -q --no-cache iproute2 iproute2-tc ethtool
COPY relay.py line.sh /
ENTRYPOINT ["/line.sh"]
