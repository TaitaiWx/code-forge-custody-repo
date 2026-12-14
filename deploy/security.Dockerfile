FROM semgrep/semgrep:1.189.0@sha256:2408c330d17e5454690bb878ecbe48161ca20dca131c763128f0dc4b01e27d40 AS sast
ENV SEMGREP_SEND_METRICS=off SEMGREP_ENABLE_VERSION_CHECK=0
COPY rules.yaml /opt/forge/rules.yaml
RUN chmod 0444 /opt/forge/rules.yaml && echo "3be23ae776ff19410f26d1da6e3d6b765014238f45897f1e784f5886609738b6  /opt/forge/rules.yaml" | sha256sum -c - && \
    command -v curl && semgrep --disable-version-check --version
