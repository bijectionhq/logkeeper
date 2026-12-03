# The Logkeeper reconciler image (`logkeeper reconcile`): the same logkeeper
# executable as the keeper image, plus the AWS CLI and the fleet program its
# roster and deploy classes drive.
# Build context: target/keeper-image (deploy/build-binaries.sh) with this
# directory's scripts and deploy/terraform/logkeeper-cluster/pki.sh copied in.
FROM public.ecr.aws/amazonlinux/amazonlinux:2023-minimal

ARG TARGETARCH
ARG LOGKEEPER_REVISION
LABEL org.opencontainers.image.source=https://github.com/bijectionhq/logkeeper \
      org.opencontainers.image.revision=${LOGKEEPER_REVISION}
RUN dnf install -y awscli-2 jq openssl util-linux && dnf clean all
COPY --chmod=0555 ${TARGETARCH}/logkeeper /usr/local/bin/logkeeper
COPY --chmod=0555 fleet.sh /usr/local/libexec/logkeeper/fleet.sh
COPY --chmod=0555 entrypoint.sh /usr/local/libexec/logkeeper/entrypoint.sh
COPY --chmod=0444 pki.sh /usr/local/lib/logkeeper/pki.sh
RUN ["/usr/local/bin/logkeeper", "--verify-image-revision"]
USER 10001:10001
EXPOSE 9548/tcp
ENTRYPOINT ["/usr/local/libexec/logkeeper/entrypoint.sh"]
