# Fork pessoal do Limusic: tradução pt-BR via DeepSeek

Este repositório é um **fork pessoal, somente para uso local no Windows**. Ele não é destinado a
issues, pull requests ou contribuição upstream. A base é o `master` do upstream
`https://github.com/SimoHypers/limusic` e o trabalho vive na branch local
`feat/traducao-letra-ptbr-deepseek`.

## O que muda

- **Tradução da letra para pt-BR com o DeepSeek**, por música, acionada **somente** pelo clique
  explícito no botão **Traduzir** no rodapé da letra (não existe no mini player).
  - Nenhuma chamada à API acontece ao abrir o app, trocar de faixa, carregar letras, trocar a
    fonte ou restaurar cache.
  - A tradução começa **desligada** em toda música nova. Esconder e mostrar de novo usa o
    resultado já obtido, sem nova chamada.
  - Modelo fixo `deepseek-flash` em `https://api.deepseek.com/chat/completions`, temperatura 0.2,
    `thinking: disabled` e `response_format: json_object`. Não há seletor de modelo, provedor ou
    idioma.
  - A letra inteira vai em uma única chamada, com título/artista/álbum e linhas numeradas pelo
    índice original (linhas vazias/instrumentais são omitidas do prompt, mas os índices das demais
    continuam iguais aos da letra original). O campo `agent` (cantor/backing vocals) é enviado
    quando existe.
  - A resposta é validada antes de aparecer ou ser cacheada (JSON, índices exatamente iguais aos
    enviados, sem duplicados/extras/faltantes, textos string e não vazios quando a linha original
    tem letras/dígitos). Resposta inválida ganha no máximo uma nova tentativa pedindo correção.
  - A tradução aparece abaixo da linha original pelo desenho que o `LyricsView` já tinha; tempos,
    palavras, sincronia e texto original não são alterados. O destaque palavra por palavra continua
    só no original.
  - Ordem ao clicar: cache local válido da IA → DeepSeek (se houver chave) → tradução da própria
    fonte como fallback (quando não há chave; pode não ser pt-BR). Sem chave e sem tradução da
    fonte, o rodapé mostra um erro curto em pt-BR orientando a configurar a chave em
    **Configurações → Letras**.
- **Mini player**: não tem rodapé nem botão; apenas espelha o estado escolhido na visão principal
  (evento `lyric-translation` + leitura da exibição ativa em memória no backend), sem chamar a API.
- **Atualizador oficial desativado**: `ui/src/lib/updater.svelte.ts` tem
  `LOCAL_FORK_UPDATES_DISABLED = true`. Nenhuma verificação silenciosa, download ou instalação de
  release do upstream acontece; a tela **Sobre** continua abrindo e mostrando a versão, e o botão
  de verificar atualização informa que atualizações oficiais estão desativadas neste fork. A oferta
  beta "novo Limusic" (`ui/src/lib/native.svelte.ts`), que também baixaria e instalaria um build do
  upstream pelo atualizador, fica desligada pelo mesmo interruptor (não faz a consulta ao manifesto
  nem instala nada). O `tauri.conf.json` não foi alterado.
- **Compatibilidade de dados**: nome do app, identificador (`com.limusic.desktop`), pasta de dados
  e schema existente não mudam. A única mudança de banco é uma tabela nova criada com
  `CREATE TABLE IF NOT EXISTS lyric_translations`; biblioteca, login e configurações existentes
  são preservados.

## Onde fica a chave do DeepSeek

- A chave é colada pelo usuário em **Configurações → Letras → Tradução para pt-BR com DeepSeek**
  (campo de senha com salvar/remover; a tela só mostra "Configurada" ou "Não configurada").
- Ela fica **somente no backend**, na linha `deepseek_api_key` da tabela `settings` do SQLite.

## Onde fica o cache

- Tabela própria `lyric_translations` (fora de `lyrics_cache`), com chave de cache que inclui
  `video_id`, hash SHA-256 estável dos textos e `agent` de todas as linhas, idioma `pt-BR`, modelo
  `deepseek-flash` e versão do prompt (`1`). Se a fonte ou o texto mudar, o hash muda e a tradução
  antiga não é reaproveitada.
- A tradução da IA não é gravada em `lyrics_cache`, não vai para o editor de letras, para o preview
  de fontes nem para submissão à comunidade Limusic Lyrics.
- "Limpar cache" nas configurações também apaga `lyric_translations`.

## Como atualizar o fork a partir do upstream

O fork não deve ser atualizado pelo atualizador do app. Para trazer uma versão nova do upstream:

```powershell
cd D:\Development\Limusic
git fetch origin
git switch feat/traducao-letra-ptbr-deepseek
git rebase origin/master
```

Se o rebase conflitar, os pontos de atrito esperados são:

- `ui/src/lib/components/LyricsView.svelte` (botão/estado de tradução e desenho das linhas)
- `ui/src/lib/components/SettingsDialog.svelte` (montagem de `DeepSeekTranslationSettings`)
- `ui/src/lib/updater.svelte.ts` (interruptor `LOCAL_FORK_UPDATES_DISABLED`)
- `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/src/db.rs`,
  `src-tauri/src/backup.rs` (comandos, registro, tabela e testes de backup)
- `ui/src/lib/api.ts`, `ui/src/lib/locales/en.json`, `ui/src/lib/locales/pt_BR.json`,
  `ui/src/lib/webprefs.ts`

Depois de resolver, rode os testes e o build de novo (veja `docs/BUILD-PLATFORMS.md`, seção
Windows). Não faça push. `src-tauri/libmpv-2.dll` e instaladores são grandes, ficam fora do git e
nunca devem ser commitados.
