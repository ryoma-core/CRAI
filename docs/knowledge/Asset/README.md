# Asset Knowledge 영역

## 목적

Asset LLM이 사용하는 3D·게임 에셋 제작 지식의 독립 소유 영역이다. General 지식의 Source, Generation, 검색 인덱스, Checkpoint와 분리한다.

## 담당 범위

- Blender 및 Blender Python API
- 모델링, 토폴로지, UV, 머티리얼, 텍스처
- 리깅, 스키닝, 애니메이션
- glTF/GLB 및 Bevy Asset Pipeline
- 캐릭터 제작, Asset QA 및 최적화

## 목표 디렉터리

로컬 분리 작업이 승인·검증된 뒤 다음 경로를 사용한다.

~~~text
D:\RYOMA-AI\Knowledge\Asset\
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

1. Asset Source만 스캔한다.
2. Asset Manifest만으로 추가·수정·삭제를 판단한다.
3. Asset Generation만 활성화한다.
4. Vector, BM25, Embedding 및 Checkpoint는 Asset 영역 안에서 관리한다.
5. General 영역의 파일이나 상태를 삭제 대상으로 판단하지 않는다.
6. Blender 파일, GLB, 텍스처, ZIP 등 바이너리는 전용 Extractor/Asset Indexer가 지원한다고 검증되기 전까지 텍스트 Extraction 대상에 넣지 않는다.
7. 변경되지 않은 문서의 Artifact와 Embedding은 재사용한다.
8. 전체 재구축은 명시적인 승인 없이는 실행하지 않는다.

## 현재 상태와 주의

이 문서는 목표 구조와 운영 규칙이다. 현재 Backend는 단일 Knowledge Source/Root 설정을 사용하므로, 이 디렉터리를 만들거나 기존 데이터를 이동하는 것만으로 Domain 격리가 완성되지 않는다. Backend의 Scope별 경로 설정, Sync Lock, Manifest, Generation 및 Retrieval Routing이 구현·검증된 뒤에만 실제 로컬 자료를 이동한다.