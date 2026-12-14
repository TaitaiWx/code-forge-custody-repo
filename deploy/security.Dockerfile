FROM semgrep/semgrep:1.189.0@sha256:2408c330d17e5454690bb878ecbe48161ca20dca131c763128f0dc4b01e27d40 AS sast
ENV SEMGREP_SEND_METRICS=off SEMGREP_ENABLE_VERSION_CHECK=0
COPY rules.yaml /opt/forge/rules.yaml
RUN chmod 0444 /opt/forge/rules.yaml && echo "3be23ae776ff19410f26d1da6e3d6b765014238f45897f1e784f5886609738b6  /opt/forge/rules.yaml" | sha256sum -c - && \
    command -v curl && semgrep --disable-version-check --version

FROM sast AS dependency
ENV OSV_SCANNER_LOCAL_DB_CACHE_DIRECTORY=/opt/forge/osv GOMEMLIMIT=768MiB GOMAXPROCS=2
COPY osv-scanner_linux_amd64 /usr/local/bin/osv-scanner
RUN echo "fb7dab19a8bd9bbe5c3189f09d4b7ee1820c9553a23bac202648a56efd2f6ee8  /usr/local/bin/osv-scanner" | sha256sum -c - && \
    chmod 0555 /usr/local/bin/osv-scanner && osv-scanner --version
COPY osv-scalibr/crates.io/all.zip /opt/forge/osv/osv-scalibr/crates.io/all.zip
COPY osv-scalibr/npm/all.zip /opt/forge/osv/osv-scalibr/npm/all.zip
RUN chmod -R a+rX /opt/forge/osv && \
    python3 -c 'import glob,sys,zipfile; sys.exit(any(zipfile.ZipFile(p).testzip() for p in glob.glob("/opt/forge/osv/osv-scalibr/*/all.zip")))'
