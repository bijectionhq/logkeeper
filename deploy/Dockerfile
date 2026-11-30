FROM scratch

ARG TARGETARCH
ARG LOGKEEPER_REVISION
LABEL org.opencontainers.image.source=https://github.com/bijectionhq/logkeeper \
      org.opencontainers.image.revision=${LOGKEEPER_REVISION}
COPY --chmod=0555 ${TARGETARCH}/logkeeper /usr/local/bin/logkeeper
RUN --network=none ["/usr/local/bin/logkeeper", "--verify-image-revision"]
USER 10001:10001
EXPOSE 5448/tcp
ENTRYPOINT ["/usr/local/bin/logkeeper", "keeper", "--config"]
CMD ["/etc/logkeeper/keeper.json"]
