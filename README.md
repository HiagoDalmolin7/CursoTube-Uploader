# CanalDesk

Aplicativo de desktop em Rust para Windows x64 que envia vídeos, edita vídeos do canal e gerencia playlists do YouTube. CanalDesk é o novo nome do CursoTube Uploader.

## Primeira conexão

1. Execute `CanalDesk.exe` ou extraia o ZIP e abra o executável. O pacote dispensa Python, Rust e instalador. Use Windows 10 ou 11 de 64 bits com suporte gráfico a OpenGL.
2. No [Google Cloud Console](https://console.cloud.google.com/), ative a [YouTube Data API v3](https://console.cloud.google.com/apis/library/youtube.googleapis.com) no projeto que emitirá o JSON. Configure a tela de consentimento e inclua sua conta na lista de usuários de teste se o projeto estiver em teste.
3. Crie ou reutilize um cliente OAuth do tipo **App para computador**. Em **Conectar com JSON**, selecione o arquivo baixado do Google.
4. Clique em **Abrir navegador padrão** ou em **Copiar link para outro perfil** e cole o link na janela do perfil correto. Escolha a conta e, se aplicável, o canal associado à conta de marca. O aplicativo aguarda até três minutos pelo retorno do navegador. Use **Cancelar** para encerrar a espera.
5. Selecione seu canal. Abra **Playlists** para criar ou editar uma playlist, ou **Enviar vídeos** para escolher um destino.

A autenticação usa retorno local em `127.0.0.1`, porta efêmera, PKCE e verificação de estado. Credenciais e tokens ficam em memória durante a execução. Conecte-se de novo ao reabrir o aplicativo. Guarde o JSON fora da pasta de código e dos arquivos de distribuição. O Google limita canais e playlists aos recursos disponíveis para o acesso concedido. Se a mesma autorização listar vários canais, reconecte-se com acesso a um único canal para criar playlists ou enviar vídeos, pois essas operações são direcionadas ao canal associado ao token pela API.

## Enviar vídeos

Escolha a pasta dos vídeos. Em **Playlist de destino**, o painel amplo mostra as playlists do canal com busca por nome ou ID e a visibilidade de cada uma. Também é possível enviar sem playlist. O nome do arquivo fornece o título inicial. Informe a visibilidade e a declaração de conteúdo infantil. A descrição pode usar {arquivo} como variável.

Marque **Organizar como série numerada** para extrair episódios de arquivos como 02 - Instalação.mp4, Aula 10.mp4 ou Episódio_12.mkv. O modelo de descrição também aceita {curso} e {episodio} nesse fluxo. Selecione **Reordenar a playlist após enviar** para aplicar a ordem por episódio à playlist inteira.

Para retomar um lote após sair, conectar uma conta diferente ou perder a rede, volte ao mesmo canal, playlist e pasta e clique em **Iniciar ou retomar lote**. O aplicativo usa SHA-256 do conteúdo para reconhecer o arquivo, consulta o deslocamento que o YouTube confirmou e reaproveita o ID de um vídeo já enviado. Se o envio tiver concluído e a inclusão na playlist falhar, repita o lote para incluir o vídeo sem reenviá-lo. Metadados do vídeo são definidos ao iniciar a sessão de envio.

O histórico por canal fica em `%LOCALAPPDATA%\CursoTubeUploaderRust\history`. Ele contém IDs de vídeos e URLs das sessões de retomada. Trate esses arquivos como dados privados. O executável é portátil e o histórico fica no usuário atual do Windows. Os dados do aplicativo Python 1.3 usam outro formato e não são migrados automaticamente. Se o servidor expirar uma sessão, confirme o vídeo no YouTube Studio antes de editar o histórico. Com o aplicativo fechado, faça backup do JSON do canal e remova apenas a entrada correspondente se confirmar que o envio não concluiu e quiser iniciá-lo de novo.

## Editar vídeos do canal

Em **Vídeos do canal**, carregue a lista e busque por título, ID ou URL. Clique em **Editar** para atualizar título, descrição, tags, visibilidade, declaração de conteúdo infantil, incorporação em outros sites e declaração de mídia sintética ou alterada. Clique em **Salvar no YouTube**. O editor confere a propriedade do vídeo e preserva o agendamento ao gravar os detalhes. Para mudar a visibilidade de um vídeo agendado, use o YouTube Studio.

O CanalDesk reutiliza o histórico de envios da versão Rust anterior no mesmo usuário do Windows.

## Gerenciar playlists

- Edite título, descrição e visibilidade. Use **Carregar vídeos** para consultar a playlist selecionada.
- Adicione um vídeo por URL do YouTube ou por ID. O programa verifica se o vídeo já pertence à playlist.
- Ordene por episódio crescente, decrescente ou título. As setas alteram a prévia. Clique em **Aplicar ordem** para gravar. Se outra sessão tiver editado a playlist, recarregue os vídeos. O YouTube exige que a playlist esteja configurada para ordenação manual.
- Selecione vídeos e escolha **Remover da playlist** para retirar apenas os itens selecionados.
- Para apagar do canal, escolha **Excluir do canal…** e digite **EXCLUIR**. A propriedade de todos os vídeos é consultada antes da primeira exclusão. A API executa alterações de lote individualmente, então uma falha ou cancelamento pode deixar um lote parcialmente aplicado. Recarregue a playlist para conferir.
- **Exportar CSV** grava a ordem exibida em UTF-8, com posição, episódio, título, ID e URL.

A API pagina as listagens, tem cotas por projeto e aplica limites próprios ao canal. A interface exibe o motivo retornado por falhas de cota, acesso e limite de envios. Cada movimento de ordenação pode consumir 50 unidades de cota. A versão limita a busca a 201 páginas por consulta, a pasta a 5.000 vídeos e o tamanho do arquivo a 256 GiB. O YouTube pode impor limites adicionais. Projetos de API não auditados podem ter envios restritos a privado, conforme as regras do Google. Cancelar um lote interrompe as próximas etapas e preserva o progresso confirmado pelo servidor. Uma solicitação já em andamento pode terminar antes do cancelamento aparecer.

## Compilar, testar e publicar

Com Rust 1.100.1 e ferramentas C++ do Visual Studio instaladas em Windows x64:

```powershell
rustup toolchain install 1.100.1 --profile minimal --component rustfmt
cargo +1.100.1 fmt --all -- --check
cargo +1.100.1 test --locked
cargo +1.100.1 build --locked --release
```

O executável é gerado em `target/release/canaldesk.exe`. O workflow Windows testa e compila os commits de `main`, valida pull requests e publica o executável, o ZIP e os hashes SHA-256 quando recebe uma tag `v*`. A conta do GitHub precisa permitir GitHub Actions no repositório.

Os testes locais usam arquivos temporários e valores de exemplo do protocolo para cobrir regras que não precisam de conta Google. Para validar uma conta real, autentique-se com um canal de teste, crie uma playlist privada, envie dois vídeos pequenos, interrompa e retome um lote, confira a ordenação, adicione um vídeo por URL e exporte o CSV. Valide a remoção e a exclusão permanente somente com vídeos descartáveis.

- [OAuth 2.0 para aplicativos de desktop](https://developers.google.com/identity/protocols/oauth2/native-app)
- [Protocolo de upload retomável](https://developers.google.com/youtube/data/guides/using_resumable_upload_protocol)
- [Edição de metadados de vídeos](https://developers.google.com/youtube/data/reference/rest/v3/videos/update)
- [Custo de cota por operação](https://developers.google.com/youtube/v3/determine_quota_cost)
- [Restrições do método videos.insert](https://developers.google.com/youtube/v3/docs/videos/insert)

Licença MIT.
