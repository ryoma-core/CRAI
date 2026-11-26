# General Knowledge 영역

## 목적

General LLM이 사용하는 엔지니어링 지식의 소유 영역이다. Asset 전용 문서와 Generation, 검색 인덱스, Checkpoint를 공유하지 않는다.

## 담당 범위

- C/C++, Rust 및 시스템 프로그래밍
- Linux, Windows Internals, 네트워크
- Active Directory, Microsoft Entra ID 및 보안
- 컴파일러, 빌드 시스템, 아키텍처 및 일반 개발 지식

## 목표 디렉터리

로컬 분리 작업이 승인·검증된 뒤 다음 경로를 사용한다.

~~~text
D:\RYOMA-AI\Knowledge\General\
├── README.md
├── Sources\
├── Generations\
├── State\
│   ├── active-generation.txt
│   ├── source-inventory.json
│   ├── knowledge-build.lock
│   └── EmbeddingCheckpoints\
└── Index\
    ├── Vector\
    └── BM25\
~~~

## 운영 규칙

1. General Source만 스캔한다.
2. General Manifest만으로 추가·수정·삭제를 판단한다.
3. General Generation만 활성화한다.
4. Vector, BM25, Embedding 및 Checkpoint는 General 영역 안에서 관리한다.
5. Asset 영역의 파일이나 상태를 삭제 대상으로 판단하지 않는다.
6. 변경되지 않은 문서의 Artifact와 Embedding은 재사용한다.
7. 전체 재구축은 명시적인 승인 없이는 실행하지 않는다.

## 현재 상태와 주의

이 문서는 목표 구조와 운영 규칙이다. 현재 Backend는 단일 Knowledge Source/Root 설정을 사용하므로, 이 디렉터리를 만들거나 기존 데이터를 이동하는 것만으로 Domain 격리가 완성되지 않는다. Backend의 Scope별 경로 설정, Sync Lock, Manifest, Generation 및 Retrieval Routing이 구현·검증된 뒤에만 실제 로컬 자료를 이동한다.