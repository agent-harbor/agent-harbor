# DPAI Arena (Developer Productivity AI Arena)

## Overview

DPAI Arena is JetBrains' open benchmarking platform for AI coding agents, designed to evaluate agents across the entire software development lifecycle. Unlike single-workflow benchmarks, DPAI Arena uses a multi-track architecture covering patching, PR review, test generation, and more.

**Status**: Being donated to the Linux Foundation for governance.

## Key Information

| Property                | Value                                                                                                                                                      |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Website**             | <https://dpaia.dev>v>                                                                                                                                      |
| **GitHub Organization** | <https://github.com/dpaia>a>                                                                                                                               |
| **Announcement**        | [JetBrains Blog](https://blog.jetbrains.com/blog/2025/10/28/introducing-developer-productivity-ai-arena-an-open-platform-for-ai-coding-agents-benchmarks/) |
| **Governance**          | Linux Foundation (pending)                                                                                                                                 |
| **First Benchmark**     | Java + Spring Framework                                                                                                                                    |
| **Infrastructure**      | TeamCity-based orchestration                                                                                                                               |

## Multi-Track Architecture

DPAI Arena evaluates agents across multiple developer workflows:

| Track                     | Description                           |
| ------------------------- | ------------------------------------- |
| **Issue → Patch**         | Bug fixes and feature implementation  |
| **PR Review**             | Analyzing and improving pull requests |
| **Coverage**              | Writing/expanding unit tests          |
| **Static Analysis**       | Code quality improvements             |
| **Repository Navigation** | Understanding unfamiliar codebases    |

## Spring Benchmark (First Release)

### Dataset Composition

- **15 open-source Spring-based projects**
- **140+ tasks** mirroring enterprise-grade requirements
- Architectures: microservices, modular monoliths, etc.

### Available Projects (from GitHub org)

| Repository                       | Description                          |
| -------------------------------- | ------------------------------------ |
| `spring-petclinic`               | Sample Spring application            |
| `spring-petclinic-rest`          | REST version of Petclinic            |
| `spring-petclinic-microservices` | Distributed Spring Cloud version     |
| `quarkus-spring-petclinic`       | Quarkus implementation               |
| `spring-boot-microshop`          | Microservice shop backend            |
| `eshop-java`                     | E-commerce backend                   |
| `train-ticket`                   | Microservice benchmark system        |
| `feature-service`                | Feature management microservice      |
| `piggymetrics`                   | Spring Boot/Cloud microservices demo |
| `ee-dataset`                     | Enterprise evaluation dataset        |

## Evaluation Methodology

Each task undergoes **two independent trials**:

1. **Generalization Trial**: Agent solves without prior hints
2. **Adaptation Trial**: Agent refines after seeing expected tests

Results are normalized to a 0-100 scale for cross-agent comparison.

## Dependencies

### Infrastructure Requirements

The current DPAI Arena implementation relies on:

- **TeamCity**: CI/CD orchestration for benchmark execution
- **Java/Kotlin**: Spring-based projects require JVM ecosystem
- **Docker**: Container-based isolation
- **Pipeline-agnostic CLI** (in development): For independent execution

### Project-Level Dependencies (Spring Benchmark)

Typical Spring project requirements:

```
- Java 17+ (LTS)
- Maven or Gradle
- Spring Boot 3.x
- Spring Cloud (for microservices)
- PostgreSQL/MySQL/H2 (databases)
- Docker Compose (for services)
```

## Nix Integration Assessment

### Difficulty: **Medium-High**

### Unique Challenges

1. **Java/JVM ecosystem**: Unlike Python-focused benchmarks, DPAI Arena requires full JVM toolchain

2. **TeamCity dependency**: Current execution requires TeamCity. The upcoming pipeline-agnostic CLI will improve this.

3. **Multi-service orchestration**: Microservice projects need Docker Compose or similar

### Nixpkgs Availability

| Dependency  | In nixpkgs | Notes                   |
| ----------- | ---------- | ----------------------- |
| Java 17/21  | ✅         | `jdk17`, `jdk21`        |
| Maven       | ✅         | `maven`                 |
| Gradle      | ✅         | `gradle`                |
| Docker      | ✅         | `docker`                |
| PostgreSQL  | ✅         | `postgresql`            |
| Spring Boot | N/A        | Managed by Maven/Gradle |

### Recommended Nix Approach

```nix
# DPAI Arena Spring benchmark environment
dpai-arena-env = pkgs.mkShell {
  buildInputs = [
    pkgs.jdk21
    pkgs.maven
    pkgs.gradle
    pkgs.docker
    pkgs.docker-compose
    pkgs.postgresql
    # For CLI when released:
    # pkgs.python3.withPackages (ps: [ /* CLI deps */ ])
  ];

  shellHook = ''
    export JAVA_HOME="${pkgs.jdk21}"
  '';
};
```

### Integration Path

1. **Wait for CLI release**: JetBrains is developing a pipeline-agnostic CLI
2. **Use Spring projects directly**: Clone and evaluate against individual projects
3. **Docker-based execution**: Run Spring apps in containers

## Agent Harbor Integration Opportunities

1. **JVM sandbox support**: Agent Harbor could extend to support JVM-based agent workloads

2. **Multi-workflow evaluation**: DPAI Arena's multi-track approach aligns with Agent Harbor's goal of comprehensive agent evaluation

3. **Enterprise focus**: Spring/Java is dominant in enterprise - valuable for Agent Harbor's business positioning

4. **Cross-benchmark orchestration**: Agent Harbor could orchestrate DPAI Arena alongside Python-based benchmarks

## Comparison with Other Benchmarks

| Aspect               | DPAI Arena       | SWE-bench     | Terminal-Bench |
| -------------------- | ---------------- | ------------- | -------------- |
| **Primary Language** | Java             | Python        | Multi-language |
| **Workflow Types**   | Multi-track      | Issue → Patch | Terminal tasks |
| **Target Users**     | Enterprise       | Research      | CLI agents     |
| **Governance**       | Linux Foundation | Princeton     | Stanford/Laude |

## Current Status

- **October 2025**: Initial launch with Spring benchmark
- **Upcoming**: Pipeline-agnostic CLI for local execution
- **Future**: Additional language/framework benchmarks

## Limitations

1. **Java-centric**: First release focuses solely on Java/Spring
2. **Enterprise bias**: May not represent all development contexts
3. **Infrastructure requirements**: Currently requires TeamCity
4. **Closed evaluation**: No public harness yet (CLI coming)

## References

- [JetBrains DPAI Arena Announcement](https://blog.jetbrains.com/blog/2025/10/28/introducing-developer-productivity-ai-arena-an-open-platform-for-ai-coding-agents-benchmarks/)
- [DPAIA Website](https://dpaia.dev)
- [DPAIA GitHub Organization](https://github.com/dpaia)
- [Linux Foundation Involvement](https://www.techzine.eu/news/devops/135840/jetbrains-launches-ai-benchmark-platform-dpai-arena/)
