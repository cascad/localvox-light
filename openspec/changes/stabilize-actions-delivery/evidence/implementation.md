# Проверка изменений GitHub Actions

В [прогоне v0.2.15](https://github.com/cascad/localvox-light/actions/runs/51160899351/job/158006373538)
Homebrew на macOS Intel при установке fish начал собирать зависимости,
включая LLVM и Rust. Задача достигла шестичасового лимита.

Для нового workflow проверены файлы из официальных релизов
[fish 4.10.0](https://github.com/fish-shell/fish-shell/releases/tag/4.10.0)
и [jq 1.8.2](https://github.com/jqlang/jq/releases/tag/jq-1.8.2).
SHA-256 пакета fish и двух файлов jq совпали с закреплёнными значениями.
Лимит подготовки инструментов на macOS составляет пять минут.

- `actionlint 1.7.12` проверил оба workflow.
- Git Bash проверил синтаксис шагов подготовки macOS и запуска delivery tests.
- Локальный прогон `test_*delivery.py` на Windows прошёл. Из 94 сценариев
  73 выполнены, 21 пропущен.
- Строгая валидация OpenSpec и проверка ссылок прошли.

Исполнение изменённого workflow на раннерах GitHub и установка пакета на
macOS остаются not-run. Тег v0.2.16 содержит прежний workflow.
